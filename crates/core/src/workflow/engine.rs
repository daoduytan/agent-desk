use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::branch::prepend_hidden_context;
use crate::hub_reader::{clean_unix_path, path_basename};
use crate::metadata::resolve_root_session_id;
use crate::models::{
    AgentType, ChatMessage, CoreError, Session, SessionStatus, deserialize_null_default,
    deserialize_opt_agent_type,
};
use crate::settings_store::SettingsStore;
use crate::workspace::WorkspacePaths;

use super::WorkflowError;
use super::dag::{is_legacy_sequential, ready_step_indices, transitive_dependents, validate_dag};
use super::models::{
    DEFAULT_WORKFLOW_NODE_ID, ExecutionPolicy, FailurePolicy, MAX_PLANNING_OUTPUT_CHARS,
    MAX_PREV_OUTPUT_CHARS, MAX_WORKFLOW_NAME_CHARS, MAX_WORKFLOW_SESSION_TITLE_CHARS,
    SupervisorEvent, SupervisorEventKind, WorkflowRetrySessionMode, WorkflowRun, WorkflowRunStatus,
    WorkflowSessionMode, WorkflowStepKind, WorkflowStepRun, WorkflowStepSpec, WorkflowStepStatus,
    WorkflowTemplate, next_run_id, next_template_id, step_specs_to_runs, tail_chars,
    truncate_chars, validate_workflow_step_specs,
};
use super::store::{
    delete_workflow_template, get_workflow_run, get_workflow_template, list_workflow_runs,
    list_workflow_runs_for_state, list_workflow_templates, upsert_workflow_run,
    upsert_workflow_template,
};
use super::supervisor::{
    FailureContext, FailureReason, SupervisorDecision, decide_supervisor_action,
};
use crate::worktree::{
    MergeOutcome, WORKTREE_DIR_NAME, WORKTREE_PREFIX, WorktreeHandle, abort_merge,
    commit_all_if_dirty, current_branch_and_dirty, ensure_feature_branch,
    merge_step_into_integration, prepare_integration_worktree, prepare_step_worktree,
    remove_worktree_and_branch, sanitize_segment,
};

const RECENT_SYNC_COMPLETED_TTL: Duration = Duration::from_secs(5);
const EARLY_UNMATCHED_EVENT_TTL: Duration = Duration::from_secs(10);

pub(crate) const ERR_MSG_MANUAL_STOP: &str = "Session stopped manually";
pub(crate) const ERR_MSG_MISSING_TARGET_SESSION: &str = "Target session no longer exists";
pub(crate) const ERR_MSG_SESSION_ERROR: &str = "Session ended with error";
pub(crate) const PAUSE_REASON_MANUAL_STOP: &str =
    "Session stopped manually — you can edit steps, retry, or skip";
pub(crate) const PAUSE_REASON_TURN_STOPPED: &str =
    "Active session was stopped manually — click Continue to run step 1";
pub(crate) const PAUSE_REASON_TURN_ERROR: &str = "Current turn failed — review and click Continue";
const NOTE_NO_LINKED_TASK: &str = "No linked Task";
const NOTE_WAITING_CURRENT_TURN: &str = "Waiting for current turn to finish...";

/// Lightweight session view consumed by [`WorkflowEngine`] from the host runtime or test fake.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkflowSessionRef {
    pub id: String,
    pub workspace_path: String,
    pub project_name: String,
    pub title: String,
    pub summary: String,
    pub agent_type: AgentType,
    pub status: SessionStatus,
    pub is_local_busy: bool,
    pub is_external_busy: bool,
    pub has_queued_prompts: bool,
    pub parent_session_id: String,
    pub group_id: String,
}

/// Typed category of a [`WorkflowPushAlert`] for notification routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkflowPushAlertKind {
    #[default]
    Checkpoint,
    Completed,
    Error,
    Paused,
}

/// Push notification payload emitted by [`WorkflowEngine`] for checkpoints, completions, pauses, and errors.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkflowPushAlert {
    pub kind: String,
    pub tag: String,
    pub title: String,
    pub body: String,
    pub url: String,
    pub session_id: String,
    pub alert_kind: WorkflowPushAlertKind,
    pub run_id: String,
    pub feature_id: String,
    pub project_name: String,
    pub workflow_name: String,
}

/// Parameters for starting a new ACP-backed workflow session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkflowStartSessionParams {
    pub workflow_run_id: String,
    pub agent_type: AgentType,
    pub workspace_path: String,
    pub prompt: String,
    pub attachments: Vec<crate::models::PromptAttachment>,
    pub model: Option<String>,
    pub hidden_context: Option<String>,
    pub session_title: Option<String>,
    pub parent_session_id: Option<String>,
    pub group_id: Option<String>,
    pub worktree: Option<crate::models::SessionWorktreeInfo>,
}

/// Parameters for sending a prompt to an existing workflow session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkflowSendPromptParams {
    pub workflow_run_id: String,
    pub session_id: String,
    pub workspace_path: String,
    pub prompt: String,
    pub attachments: Vec<crate::models::PromptAttachment>,
    pub model: Option<String>,
    pub hidden_context: Option<String>,
}

/// Runtime adapter bridging [`WorkflowEngine`] to local workspace validation and session execution.
pub trait WorkflowSessionRunner: Send + Sync {
    fn validate_workspace_path(&self, raw_path: &str) -> Result<(String, String), WorkflowError>;
    fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef>;
    fn is_session_busy(&self, session_id: &str) -> bool;
    fn extract_session_output(&self, session_id: &str) -> String;

    /// Extracts the latest assistant output with a generous cap for AI planning JSON parsing.
    ///
    /// Defaults to [`Self::extract_session_output`] for backwards compatibility with custom runners.
    fn extract_session_output_raw(&self, session_id: &str) -> String {
        self.extract_session_output(session_id)
    }

    /// Validates/normalizes step attachments for a target workspace before workflow state is mutated.
    fn validate_and_normalize_step_attachments(
        &self,
        attachments: &[crate::models::PromptAttachment],
        _workspace_path: &str,
        _allowed_workflow_run_id: Option<&str>,
    ) -> Result<Vec<crate::models::PromptAttachment>, WorkflowError> {
        // Structural default: workflow core validation already normalized shape.
        // Server runner overrides this to resolve workspace/upload records.
        Ok(attachments.to_vec())
    }

    fn start_new_session(
        &self,
        params: WorkflowStartSessionParams,
    ) -> Result<String, WorkflowError>;

    fn send_prompt(&self, params: WorkflowSendPromptParams) -> Result<(), WorkflowError>;

    fn stop_session(&self, session_id: &str) -> bool;
}

/// Callback sink notified outside [`WorkflowEngine`]'s internal mutex on state, push, and sweep events.
pub trait WorkflowNotifier: Send + Sync {
    fn on_state_changed(&self);
    fn on_push(&self, alert: WorkflowPushAlert);
    fn sweep_auto_approve_for_run(&self);
}

/// Lock-free lifecycle callbacks bridging [`WorkflowEngine`] to feature/task state updates.
///
/// Implementations may safely call back into [`WorkflowEngine`] (e.g. `list_runs`) because
/// [`WorkflowEngine`] guarantees its internal mutex and hook `RwLock` are never held across
/// any callback invocation.
pub trait WorkflowTaskHook: Send + Sync {
    fn on_update_task_status(
        &self,
        feature_id: &str,
        task_id: &str,
        target_status: &str,
        run_id: &str,
        now_ms: i64,
    ) -> Result<bool, WorkflowError>;

    fn on_step_started(&self, feature_id: &str, task_id: &str, run_id: &str, now_ms: i64);

    fn on_step_session_linked(
        &self,
        feature_id: &str,
        task_id: &str,
        run_id: &str,
        is_planning: bool,
        session_id: &str,
        now_ms: i64,
    );

    fn on_step_completed(
        &self,
        feature_id: &str,
        task_id: &str,
        run_id: &str,
        is_planning: bool,
        output_summary: &str,
        now_ms: i64,
    );

    fn on_step_failed(
        &self,
        feature_id: &str,
        task_id: &str,
        run_id: &str,
        is_planning: bool,
        error_message: &str,
        now_ms: i64,
    );

    fn on_run_terminal(
        &self,
        feature_id: &str,
        run_id: &str,
        is_planning: bool,
        status: WorkflowRunStatus,
        now_ms: i64,
    );

    fn on_spec_draft_completed(
        &self,
        feature_id: &str,
        run_id: &str,
        output_summary: &str,
        now_ms: i64,
    ) {
        let _ = (feature_id, run_id, output_summary, now_ms);
    }

    fn on_spec_draft_failed(
        &self,
        feature_id: &str,
        run_id: &str,
        error_message: &str,
        now_ms: i64,
    ) {
        let _ = (feature_id, run_id, error_message, now_ms);
    }

    fn on_spec_draft_terminal(
        &self,
        feature_id: &str,
        run_id: &str,
        status: WorkflowRunStatus,
        now_ms: i64,
    ) {
        let _ = (feature_id, run_id, status, now_ms);
    }
}

/// Request payload for creating or updating a [`WorkflowTemplate`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TemplateInput {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub default_project_name: String,
    #[serde(default, deserialize_with = "deserialize_opt_agent_type")]
    pub default_agent: Option<AgentType>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub auto_approve: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub steps: Vec<WorkflowStepSpec>,
}

/// Request payload for starting a new [`WorkflowRun`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StartRunInput {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub template_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub node_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub workspace_path: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub project_name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub task_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub feature_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub is_feature_planning: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub is_feature_spec_draft: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub attach_session_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub parent_session_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub group_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub session_title: String,
    #[serde(default, deserialize_with = "deserialize_opt_agent_type")]
    pub default_agent: Option<AgentType>,
    #[serde(default)]
    pub auto_approve: Option<bool>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub input_title: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub input_description: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub steps: Vec<WorkflowStepSpec>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub execution_policy: ExecutionPolicy,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub feature_branch: String,
}

/// Configuration for constructing a [`WorkflowEngine`].
#[derive(Clone)]
pub struct WorkflowEngineConfig {
    pub paths: WorkspacePaths,
    pub settings_store: Option<Arc<SettingsStore>>,
    pub runner: Option<Arc<dyn WorkflowSessionRunner>>,
    pub notifier: Option<Arc<dyn WorkflowNotifier>>,
    pub node_id: String,
}

impl fmt::Debug for WorkflowEngineConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkflowEngineConfig")
            .field("paths", &self.paths)
            .field("has_settings_store", &self.settings_store.is_some())
            .field("has_runner", &self.runner.is_some())
            .field("has_notifier", &self.notifier.is_some())
            .field("node_id", &self.node_id)
            .finish()
    }
}

/// Thread-safe multi-step workflow execution engine shared by desktop UI and HTTP/WS server.
#[derive(Clone)]
pub struct WorkflowEngine {
    pub(crate) inner: Arc<WorkflowEngineInner>,
}

impl fmt::Debug for WorkflowEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkflowEngine")
            .field("node_id", &self.current_node_id())
            .finish_non_exhaustive()
    }
}

pub(crate) struct WorkflowEngineInner {
    pub(crate) paths: WorkspacePaths,
    pub(crate) settings_store: Option<Arc<SettingsStore>>,
    pub(crate) runner: Option<Arc<dyn WorkflowSessionRunner>>,
    pub(crate) notifier: Option<Arc<dyn WorkflowNotifier>>,
    pub(crate) task_hook: RwLock<Option<Arc<dyn WorkflowTaskHook>>>,
    pub(crate) node_id: RwLock<String>,
    pub(crate) mu: Mutex<EngineState>,
    pub(crate) auto_approve_sessions: Arc<RwLock<HashSet<String>>>,
}

#[derive(Default)]
pub(crate) struct EngineState {
    pub(crate) closed: bool,
    pub(crate) dispatch_seq: u64,
    pub(crate) in_flight_dispatch: HashMap<String, InFlightDispatch>,
    pub(crate) dag_in_flight: HashMap<(String, usize), InFlightDispatch>,
    pub(crate) dag_finalizing: HashSet<(String, usize)>,
    pub(crate) dag_merge_locks: HashMap<String, Arc<Mutex<()>>>,
    pub(crate) dag_tried_agents: HashMap<(String, usize), Vec<AgentType>>,
    pub(crate) recent_sync_completed: HashMap<String, Instant>,
    pub(crate) early_unmatched_events: HashMap<String, (Instant, EarlySessionEvent)>,
    pub(crate) workers: Vec<JoinHandle<()>>,
}

#[derive(Debug, Clone)]
pub(crate) struct InFlightDispatch {
    pub(crate) step_index: usize,
    pub(crate) seq: u64,
    pub(crate) session_id: String,
    pub(crate) is_feature_planning: bool,
    pub(crate) early_completed: bool,
    pub(crate) early_completed_output: Option<String>,
    pub(crate) early_completed_raw_output: Option<String>,
    pub(crate) early_stopped: bool,
    pub(crate) early_error: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum EarlySessionEvent {
    Completed {
        output: String,
        raw_output: Option<String>,
    },
    Stopped,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DispatchMode {
    Continue,
    New,
    NewSub,
}

#[derive(Debug, Clone)]
pub(crate) struct DispatchJob {
    pub(crate) run_id: String,
    pub(crate) step_index: usize,
    pub(crate) seq: u64,
    pub(crate) mode: DispatchMode,
    pub(crate) session_id: String,
    pub(crate) is_feature_planning: bool,
    pub(crate) agent_type: AgentType,
    pub(crate) model: Option<String>,
    pub(crate) hidden_context: Option<String>,
    pub(crate) session_title: Option<String>,
    pub(crate) parent_session_id: Option<String>,
    pub(crate) group_id: Option<String>,
    pub(crate) workspace_path: String,
    pub(crate) prompt: String,
    pub(crate) attachments: Vec<crate::models::PromptAttachment>,
}

#[derive(Debug, Clone)]
pub(crate) enum TaskHookEvent {
    StepStarted {
        feature_id: String,
        task_id: String,
        run_id: String,
        now_ms: i64,
    },
    StepSessionLinked {
        feature_id: String,
        task_id: String,
        run_id: String,
        is_planning: bool,
        session_id: String,
        now_ms: i64,
    },
    StepCompleted {
        feature_id: String,
        task_id: String,
        run_id: String,
        is_planning: bool,
        is_spec_draft: bool,
        output_summary: String,
        now_ms: i64,
    },
    StepFailed {
        feature_id: String,
        task_id: String,
        run_id: String,
        is_planning: bool,
        is_spec_draft: bool,
        error_message: String,
        now_ms: i64,
    },
    RunTerminal {
        feature_id: String,
        run_id: String,
        is_planning: bool,
        is_spec_draft: bool,
        status: WorkflowRunStatus,
        now_ms: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TaskStatusKey {
    pub(crate) run_id: String,
    pub(crate) step_index: usize,
    pub(crate) feature_id: String,
    pub(crate) task_id: String,
    pub(crate) target_status: String,
}

/// Per-invocation cache storing `on_update_task_status` results fetched outside `mu`.
///
/// Created fresh on the stack for each outer workflow call and consumed via `take` so retries
/// and rewinds across turns never reuse stale hook responses.
#[derive(Debug, Default)]
pub(crate) struct TaskStatusCache {
    entries: HashMap<TaskStatusKey, Result<bool, WorkflowError>>,
}

impl TaskStatusCache {
    pub(crate) fn insert(&mut self, key: TaskStatusKey, result: Result<bool, WorkflowError>) {
        self.entries.insert(key, result);
    }

    pub(crate) fn take(&mut self, key: &TaskStatusKey) -> Option<Result<bool, WorkflowError>> {
        self.entries.remove(key)
    }
}

#[derive(Debug)]
pub(crate) enum PendingAdvance {
    SessionInfo {
        run_id: String,
        missing: Vec<String>,
    },
    TaskStatus(Box<TaskStatusKey>),
}

#[derive(Debug, Default)]
pub(crate) struct DagAdvanceEffects {
    /// DAG run to schedule (plus checkpoint-gated merges) after `mu` is released.
    pub(crate) dag_schedule: Option<(String, i64)>,
    /// Standalone `EvaluateResult` job spawned for a legacy sequential run after `mu` is released.
    pub(crate) eval_job: Option<(String, usize, i64)>,
    /// Standalone `RunScript` job spawned for a legacy sequential run after `mu` is released.
    pub(crate) script_job: Option<(String, usize, i64)>,
}

#[derive(Debug, Default)]
pub(crate) struct AdvanceEffects {
    pub(crate) job: Option<Box<DispatchJob>>,
    pub(crate) pushes: Vec<WorkflowPushAlert>,
    pub(crate) hook_events: Vec<TaskHookEvent>,
    /// Run IDs that reached a terminal state (`Completed`/`Cancelled`) during this
    /// advance; their unbound workflow uploads are cleaned up after `mu` is released.
    pub(crate) cleanup_run_ids: Vec<String>,
    /// Boxed DAG/evaluate follow-up work to keep `AdvanceEffects` compact for callers.
    pub(crate) dag: Option<Box<DagAdvanceEffects>>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct CachedSessionInfo {
    pub(crate) session: Option<WorkflowSessionRef>,
    pub(crate) is_busy: bool,
    pub(crate) output: Option<String>,
    pub(crate) raw_output: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct RunnerSessionCache {
    pub(crate) has_runner: bool,
    pub(crate) entries: HashMap<String, CachedSessionInfo>,
}

impl RunnerSessionCache {
    pub(crate) fn new(has_runner: bool) -> Self {
        Self {
            has_runner,
            entries: HashMap::new(),
        }
    }

    pub(crate) fn has_entry(&self, session_id: &str, need_output: bool) -> bool {
        self.has_entry_with_raw(session_id, need_output, false)
    }

    pub(crate) fn has_entry_with_raw(
        &self,
        session_id: &str,
        need_output: bool,
        need_raw_output: bool,
    ) -> bool {
        if !self.has_runner {
            return true;
        }
        let sid = session_id.trim();
        if sid.is_empty() {
            return true;
        }
        match self.entries.get(sid) {
            None => false,
            Some(entry) => {
                (!need_output || entry.output.is_some())
                    && (!need_raw_output || entry.raw_output.is_some())
            }
        }
    }

    pub(crate) fn contains(&self, session_id: &str) -> bool {
        self.has_entry(session_id, false)
    }

    pub(crate) fn get_entry(&self, session_id: &str) -> Option<&CachedSessionInfo> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return None;
        }
        self.entries.get(sid)
    }

    pub(crate) fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
        self.get_entry(session_id).and_then(|e| e.session.clone())
    }

    pub(crate) fn session_exists(&self, session_id: &str) -> bool {
        self.get_entry(session_id)
            .is_some_and(|e| e.session.is_some())
    }

    pub(crate) fn is_session_local_busy(&self, session_id: &str) -> bool {
        self.get_entry(session_id)
            .and_then(|e| e.session.as_ref())
            .is_some_and(|s| s.is_local_busy)
    }

    pub(crate) fn is_session_busy(&self, session_id: &str) -> bool {
        self.get_entry(session_id)
            .is_some_and(|e| e.is_busy || e.session.as_ref().is_some_and(|s| s.is_local_busy))
    }

    pub(crate) fn session_summary(&self, session_id: &str) -> String {
        self.get_entry(session_id)
            .and_then(|e| e.session.as_ref())
            .map(|s| s.summary.clone())
            .unwrap_or_default()
    }
}

#[derive(Debug)]
pub(crate) enum AdvanceOutcome {
    Ready(AdvanceEffects),
    NeedSessionInfo(Vec<String>),
    ApplyTaskStatus {
        run_id: String,
        step_index: usize,
        feature_id: String,
        task_id: String,
        target_status: String,
    },
}

pub(crate) fn split_advance_outcome(
    run_id: &str,
    outcome: AdvanceOutcome,
) -> (Option<AdvanceEffects>, Option<PendingAdvance>) {
    match outcome {
        AdvanceOutcome::Ready(eff) => (Some(eff), None),
        AdvanceOutcome::NeedSessionInfo(missing) => (
            None,
            Some(PendingAdvance::SessionInfo {
                run_id: run_id.to_string(),
                missing,
            }),
        ),
        AdvanceOutcome::ApplyTaskStatus {
            run_id,
            step_index,
            feature_id,
            task_id,
            target_status,
        } => (
            None,
            Some(PendingAdvance::TaskStatus(Box::new(TaskStatusKey {
                run_id,
                step_index,
                feature_id,
                task_id,
                target_status,
            }))),
        ),
    }
}

#[derive(Debug)]
pub(crate) enum WakeOutcome {
    None,
    Woke(AdvanceEffects),
    NeedRunAdvance {
        run_id: String,
        pending: PendingAdvance,
        effects_so_far: AdvanceEffects,
    },
    NeedSessionInfo(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BusyCheckOutcome {
    Busy,
    Free,
    NeedSessionInfo(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TargetResolveOutcome {
    Resolved {
        mode: DispatchMode,
        session_id: String,
    },
    NeedSessionInfo(Vec<String>),
}

pub(crate) enum CompletedStep {
    RetryMissing {
        missing: Vec<String>,
        include_raw_output: bool,
    },
    Proceed {
        consumed: bool,
        notify: bool,
        primary_eff: Option<Box<AdvanceEffects>>,
        primary_pending: Option<PendingAdvance>,
        wake_eff: Option<Box<AdvanceEffects>>,
        wake_need_retry: Option<Vec<String>>,
        wake_pending: Option<PendingAdvance>,
    },
}

pub(crate) fn append_effects(dst: &mut AdvanceEffects, src: AdvanceEffects) {
    dst.hook_events.extend(src.hook_events);
    dst.pushes.extend(src.pushes);
    for rid in src.cleanup_run_ids {
        if !dst.cleanup_run_ids.iter().any(|existing| existing == &rid) {
            dst.cleanup_run_ids.push(rid);
        }
    }
    if let Some(job) = src.job {
        dst.job = Some(job);
    }
    if let Some(src_dag) = src.dag {
        let dst_dag = dst.dag.get_or_insert_with(Box::default);
        if let Some(sched) = src_dag.dag_schedule {
            dst_dag.dag_schedule = Some(sched);
        }
        if let Some(eval) = src_dag.eval_job {
            dst_dag.eval_job = Some(eval);
        }
        if let Some(script) = src_dag.script_job {
            dst_dag.script_job = Some(script);
        }
    }
}

pub(crate) fn collect_run_session_ids(run: &WorkflowRun) -> Vec<String> {
    let mut ids = Vec::new();
    append_unique_string(&mut ids, &run.current_session_id);
    append_unique_string(&mut ids, &run.attached_session_id);
    append_unique_string(&mut ids, &run.parent_session_id);
    append_unique_string(&mut ids, &run.waiting_target_session_id);
    for sid in &run.session_ids {
        append_unique_string(&mut ids, sid);
    }
    for st in &run.steps {
        append_unique_string(&mut ids, &st.session_id);
        append_unique_string(&mut ids, &st.spec.target_session_id);
    }
    ids
}

pub(crate) fn collect_spec_target_session_ids(specs: &[WorkflowStepSpec]) -> Vec<String> {
    let mut ids = Vec::new();
    for sp in specs {
        if sp.kind == WorkflowStepKind::AgentPrompt
            && sp.session_mode == Some(WorkflowSessionMode::Existing)
        {
            append_unique_string(&mut ids, &sp.target_session_id);
        }
    }
    ids
}

pub(crate) fn collect_missing_with_ancestors(
    cache: &RunnerSessionCache,
    ids: &[String],
    need_output: bool,
) -> Vec<String> {
    if !cache.has_runner {
        return Vec::new();
    }
    let mut missing = Vec::new();
    for raw in ids {
        let sid = raw.trim();
        if sid.is_empty() {
            continue;
        }
        if !cache.has_entry(sid, need_output) {
            append_unique_string(&mut missing, sid);
            continue;
        }
        let mut cur = sid.to_string();
        let mut visited = HashSet::new();
        for _ in 0..32 {
            if !visited.insert(cur.clone()) {
                break;
            }
            let Some(entry) = cache.entries.get(&cur) else {
                append_unique_string(&mut missing, &cur);
                break;
            };
            let Some(ref sess) = entry.session else {
                break;
            };
            let parent = sess.parent_session_id.trim();
            if parent.is_empty() {
                break;
            }
            cur = parent.to_string();
        }
    }
    missing
}

impl WorkflowEngine {
    /// Creates a new [`WorkflowEngine`] from `cfg` and seeds the in-memory `auto_approve` session set.
    pub fn new(cfg: WorkflowEngineConfig) -> Self {
        let node_id = {
            let trimmed = cfg.node_id.trim();
            if trimmed.is_empty() {
                DEFAULT_WORKFLOW_NODE_ID.to_string()
            } else {
                trimmed.to_string()
            }
        };
        let engine = Self {
            inner: Arc::new(WorkflowEngineInner {
                paths: cfg.paths,
                settings_store: cfg.settings_store,
                runner: cfg.runner,
                notifier: cfg.notifier,
                task_hook: RwLock::new(None),
                node_id: RwLock::new(node_id),
                mu: Mutex::new(EngineState::default()),
                auto_approve_sessions: Arc::new(RwLock::new(HashSet::new())),
            }),
        };
        if let Some(ref store) = engine.inner.settings_store {
            engine.rebuild_auto_approve_sessions_locked(store);
        }
        engine
    }

    /// Installs the [`WorkflowTaskHook`] invoked outside `mu` for task status updates and
    /// workflow/step lifecycle events.
    pub fn set_task_hook(&self, hook: Arc<dyn WorkflowTaskHook>) {
        let mut guard = self
            .inner
            .task_hook
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(hook);
    }

    pub(crate) fn task_hook(&self) -> Option<Arc<dyn WorkflowTaskHook>> {
        self.inner
            .task_hook
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(crate) fn emit_hook_events(&self, events: Vec<TaskHookEvent>) {
        if events.is_empty() {
            return;
        }
        let Some(hook) = self.task_hook() else {
            return;
        };
        for event in events {
            match event {
                TaskHookEvent::StepStarted {
                    feature_id,
                    task_id,
                    run_id,
                    now_ms,
                } => hook.on_step_started(&feature_id, &task_id, &run_id, now_ms),
                TaskHookEvent::StepSessionLinked {
                    feature_id,
                    task_id,
                    run_id,
                    is_planning,
                    session_id,
                    now_ms,
                } => hook.on_step_session_linked(
                    &feature_id,
                    &task_id,
                    &run_id,
                    is_planning,
                    &session_id,
                    now_ms,
                ),
                TaskHookEvent::StepCompleted {
                    feature_id,
                    task_id,
                    run_id,
                    is_planning,
                    is_spec_draft,
                    output_summary,
                    now_ms,
                } => {
                    if is_spec_draft {
                        hook.on_spec_draft_completed(&feature_id, &run_id, &output_summary, now_ms);
                    } else {
                        hook.on_step_completed(
                            &feature_id,
                            &task_id,
                            &run_id,
                            is_planning,
                            &output_summary,
                            now_ms,
                        );
                    }
                }
                TaskHookEvent::StepFailed {
                    feature_id,
                    task_id,
                    run_id,
                    is_planning,
                    is_spec_draft,
                    error_message,
                    now_ms,
                } => {
                    if is_spec_draft {
                        hook.on_spec_draft_failed(&feature_id, &run_id, &error_message, now_ms);
                    } else {
                        hook.on_step_failed(
                            &feature_id,
                            &task_id,
                            &run_id,
                            is_planning,
                            &error_message,
                            now_ms,
                        );
                    }
                }
                TaskHookEvent::RunTerminal {
                    feature_id,
                    run_id,
                    is_planning,
                    is_spec_draft,
                    status,
                    now_ms,
                } => {
                    if is_spec_draft {
                        hook.on_spec_draft_terminal(&feature_id, &run_id, status, now_ms);
                    } else {
                        hook.on_run_terminal(&feature_id, &run_id, is_planning, status, now_ms);
                    }
                }
            }
        }
    }

    pub(crate) fn apply_task_status_to_cache(
        &self,
        task_cache: &mut TaskStatusCache,
        req: TaskStatusKey,
        now_ms: i64,
    ) {
        let res = match self.task_hook() {
            Some(hook) => hook.on_update_task_status(
                &req.feature_id,
                &req.task_id,
                &req.target_status,
                &req.run_id,
                now_ms,
            ),
            None => Ok(false),
        };
        task_cache.insert(req, res);
    }

    pub(crate) fn resolve_pending_advance(
        &self,
        pending: PendingAdvance,
        now_ms: i64,
        cache: &mut RunnerSessionCache,
        task_cache: &mut TaskStatusCache,
    ) -> Option<(WorkflowRun, AdvanceEffects)> {
        let run_id = match pending {
            PendingAdvance::SessionInfo { run_id, missing } => {
                if !missing.is_empty() {
                    self.populate_cache(cache, &missing, false);
                }
                run_id
            }
            PendingAdvance::TaskStatus(req) => {
                let run_id = req.run_id.clone();
                self.apply_task_status_to_cache(task_cache, *req, now_ms);
                run_id
            }
        };
        self.advance_persisted_run_loop(&run_id, now_ms, cache, task_cache)
    }

    pub(crate) fn finish_pending_advance(
        &self,
        pending: PendingAdvance,
        now_ms: i64,
        cache: &mut RunnerSessionCache,
        task_cache: &mut TaskStatusCache,
        run_out: &mut WorkflowRun,
        eff_opt: &mut Option<AdvanceEffects>,
    ) {
        if let Some(eff) = eff_opt.as_mut()
            && !eff.hook_events.is_empty()
        {
            self.emit_hook_events(std::mem::take(&mut eff.hook_events));
        }
        if let Some((advanced_run, extra_eff)) =
            self.resolve_pending_advance(pending, now_ms, cache, task_cache)
        {
            *run_out = advanced_run;
            let combined = eff_opt.get_or_insert_with(AdvanceEffects::default);
            append_effects(combined, extra_eff);
        }
    }

    /// Updates the default `node_id` stamped onto newly created workflow runs.
    ///
    /// Falls back to [`DEFAULT_WORKFLOW_NODE_ID`] when `node_id` is blank.
    pub fn set_node_id(&self, node_id: String) {
        let trimmed = node_id.trim();
        let next = if trimmed.is_empty() {
            DEFAULT_WORKFLOW_NODE_ID.to_string()
        } else {
            trimmed.to_string()
        };
        let mut guard = self
            .inner
            .node_id
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = next;
    }

    /// Returns the current default `node_id`.
    pub fn current_node_id(&self) -> String {
        self.inner
            .node_id
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Returns a lock-free snapshot of session IDs currently covered by active `autoApprove` runs.
    pub fn auto_approve_session_snapshot(&self) -> HashSet<String> {
        self.inner
            .auto_approve_sessions
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Lists all effective workflow templates sorted by `updatedAt DESC, id ASC`.
    pub fn list_templates(&self) -> Result<Vec<WorkflowTemplate>, WorkflowError> {
        let store = self.require_store()?;
        list_workflow_templates(&self.inner.paths, store)
    }

    /// Fetches a single workflow template by ID.
    pub fn get_template(&self, id: &str) -> Result<WorkflowTemplate, WorkflowError> {
        let store = self.require_store()?;
        let tid = id.trim();
        if tid.is_empty() {
            return Err(WorkflowError::NotFound {
                code: "workflow_template_not_found",
                message: "Workflow template not found".to_string(),
            });
        }
        get_workflow_template(&self.inner.paths, store, tid)?.ok_or_else(|| {
            WorkflowError::NotFound {
                code: "workflow_template_not_found",
                message: format!("Workflow template '{tid}' not found"),
            }
        })
    }

    /// Validates and persists a new reusable [`WorkflowTemplate`].
    pub fn create_template(
        &self,
        input: TemplateInput,
        now_ms: i64,
    ) -> Result<WorkflowTemplate, WorkflowError> {
        let store = self.require_store()?;
        let validated = validate_template_input(&input)?;
        let tpl = WorkflowTemplate {
            id: next_template_id(now_ms),
            name: validated.name,
            description: validated.description,
            default_project_name: validated.default_project_name,
            default_agent: validated.default_agent,
            auto_approve: input.auto_approve,
            steps: validated.steps,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            ..Default::default()
        };
        {
            let _guard = self.lock_mu();
            upsert_workflow_template(store, &tpl)?;
        }
        self.notify_state_changed();
        Ok(tpl)
    }

    /// Updates an existing [`WorkflowTemplate`] by ID.
    pub fn update_template(
        &self,
        id: &str,
        input: TemplateInput,
        now_ms: i64,
    ) -> Result<WorkflowTemplate, WorkflowError> {
        let store = self.require_store()?;
        let tid = id.trim();
        if tid.is_empty() {
            return Err(WorkflowError::NotFound {
                code: "workflow_template_not_found",
                message: "Workflow template not found".to_string(),
            });
        }
        let validated = validate_template_input(&input)?;

        let updated =
            {
                let _guard = self.lock_mu();
                let mut existing = get_workflow_template(&self.inner.paths, store, tid)?
                    .ok_or_else(|| WorkflowError::NotFound {
                        code: "workflow_template_not_found",
                        message: format!("Workflow template '{tid}' not found"),
                    })?;
                existing.name = validated.name;
                existing.description = validated.description;
                existing.default_project_name = validated.default_project_name;
                existing.default_agent = validated.default_agent;
                existing.auto_approve = input.auto_approve;
                existing.steps = validated.steps;
                existing.updated_at_ms = now_ms;
                upsert_workflow_template(store, &existing)?;
                existing
            };
        self.notify_state_changed();
        Ok(updated)
    }

    /// Deletes a [`WorkflowTemplate`] (using a `state.db` tombstone if present in `hub.db`).
    pub fn delete_template(&self, id: &str, now_ms: i64) -> Result<(), WorkflowError> {
        let store = self.require_store()?;
        {
            let _guard = self.lock_mu();
            delete_workflow_template(&self.inner.paths, store, id, now_ms)?;
        }
        self.notify_state_changed();
        Ok(())
    }

    /// Lists workflow runs matching optional `status`, `project`, and `session_id` filters.
    pub fn list_runs(
        &self,
        status: Option<&str>,
        project: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<Vec<WorkflowRun>, WorkflowError> {
        let store = self.require_store()?;
        let runs = list_workflow_runs(&self.inner.paths, store)?;
        let status_filter = status.map(str::trim).filter(|s| !s.is_empty());
        let project_filter = project.map(str::trim).filter(|s| !s.is_empty());
        let session_filter = session_id.map(str::trim).filter(|s| !s.is_empty());

        Ok(runs
            .into_iter()
            .filter(|run| {
                if let Some(st) = status_filter {
                    if st.eq_ignore_ascii_case("active") {
                        if !run.status.is_active() {
                            return false;
                        }
                    } else if !run.status.as_str().eq_ignore_ascii_case(st) {
                        return false;
                    }
                }
                if let Some(proj) = project_filter {
                    let matches_name = run.project_name.eq_ignore_ascii_case(proj);
                    let matches_ws = same_workspace_path(&run.workspace_path, proj)
                        && !run.workspace_path.trim().is_empty()
                        && proj.contains('/');
                    if !matches_name && !matches_ws {
                        return false;
                    }
                }
                if let Some(sid) = session_filter
                    && !workflow_run_references_session(run, sid)
                {
                    return false;
                }
                true
            })
            .collect())
    }

    /// Lists all active workflow runs plus at most `max_finished` recent terminal runs.
    pub fn list_runs_for_state(
        &self,
        max_finished: usize,
    ) -> Result<Vec<WorkflowRun>, WorkflowError> {
        let store = self.require_store()?;
        list_workflow_runs_for_state(&self.inner.paths, store, max_finished)
    }

    /// Fetches a single [`WorkflowRun`] by ID.
    pub fn get_run(&self, id: &str) -> Result<WorkflowRun, WorkflowError> {
        let store = self.require_store()?;
        let rid = id.trim();
        if rid.is_empty() {
            return Err(WorkflowError::NotFound {
                code: "workflow_run_not_found",
                message: "Workflow run not found".to_string(),
            });
        }
        get_workflow_run(&self.inner.paths, store, rid)?.ok_or_else(|| WorkflowError::NotFound {
            code: "workflow_run_not_found",
            message: format!("Workflow run '{rid}' not found"),
        })
    }

    /// Validates, persists, and starts executing a new [`WorkflowRun`].
    pub fn start_run(
        &self,
        input: StartRunInput,
        now_ms: i64,
    ) -> Result<WorkflowRun, WorkflowError> {
        let store = self.require_store()?;
        let runner = self.require_runner()?;

        if input.name.contains('\0')
            || input.session_title.contains('\0')
            || input.input_title.contains('\0')
            || input.input_description.contains('\0')
            || input.feature_id.contains('\0')
        {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_input",
                message: "Workflow fields cannot contain NUL bytes".to_string(),
            });
        }

        let template_id = input.template_id.trim().to_string();
        let template = if !template_id.is_empty() {
            Some(
                get_workflow_template(&self.inner.paths, store, &template_id)?.ok_or_else(
                    || WorkflowError::NotFound {
                        code: "workflow_template_not_found",
                        message: format!("Workflow template '{template_id}' not found"),
                    },
                )?,
            )
        } else {
            None
        };

        let raw_specs = if input.steps.is_empty()
            && let Some(ref tpl) = template
        {
            tpl.steps.clone()
        } else {
            input.steps.clone()
        };
        let norm_specs = validate_workflow_step_specs(&raw_specs, false, false, false)?;
        let is_dag = !is_legacy_sequential(&norm_specs);
        if is_dag {
            validate_dag(&norm_specs)?;
        }
        let execution_policy = if input.execution_policy != ExecutionPolicy::default() {
            input.execution_policy.normalized()
        } else if let Some(ref tpl) = template {
            tpl.execution_policy.normalized()
        } else {
            ExecutionPolicy::default().normalized()
        };
        let requested_feature_branch = input.feature_branch.trim().to_string();
        let attach_sid = input.attach_session_id.trim().to_string();
        let raw_parent = input.parent_session_id.trim().to_string();

        // Pre-populate session cache OUTSIDE `self.inner.mu` so no runner calls happen under lock.
        let mut cache = self.new_session_cache();
        let spec_target_ids = collect_spec_target_session_ids(&norm_specs);
        if !spec_target_ids.is_empty() {
            self.populate_cache(&mut cache, &spec_target_ids, false);
        }
        if !raw_parent.is_empty() {
            self.populate_cache(&mut cache, std::slice::from_ref(&raw_parent), false);
        }
        if !attach_sid.is_empty() {
            self.populate_cache(&mut cache, std::slice::from_ref(&attach_sid), true);
        }

        validate_existing_step_guards_from_cache(&cache, &norm_specs)?;

        let attached_sess = if !attach_sid.is_empty() {
            let sess = cache
                .get_session(&attach_sid)
                .ok_or_else(|| WorkflowError::NotFound {
                    code: "session_not_found",
                    message: format!("Session '{attach_sid}' not found"),
                })?;
            ensure_session_attachable(&sess)?;
            Some(sess)
        } else {
            None
        };

        let parent_session_id = if raw_parent.is_empty() {
            String::new()
        } else {
            resolve_root_from_cache(&cache, &raw_parent)
                .ok()
                .flatten()
                .ok_or_else(|| WorkflowError::NotFound {
                    code: "session_not_found",
                    message: format!("Parent session '{raw_parent}' not found"),
                })?
        };

        let raw_ws = {
            let ws = input.workspace_path.trim();
            if !ws.is_empty() {
                ws.to_string()
            } else if let Some(ref sess) = attached_sess {
                sess.workspace_path.trim().to_string()
            } else {
                String::new()
            }
        };
        if raw_ws.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_workspace",
                message: "workspacePath is required".to_string(),
            });
        }
        let (clean_ws, runner_project) = runner.validate_workspace_path(&raw_ws)?;

        let project_name = first_non_empty(&[
            input.project_name.trim(),
            runner_project.trim(),
            attached_sess
                .as_ref()
                .map(|s| s.project_name.trim())
                .unwrap_or(""),
            &path_basename(&clean_ws),
        ]);
        let node_id = {
            let n = input.node_id.trim();
            if n.is_empty() {
                self.current_node_id()
            } else {
                n.to_string()
            }
        };
        let default_agent = if let Some(agent) = input.default_agent {
            agent
        } else if let Some(ref sess) = attached_sess {
            sess.agent_type.clone()
        } else if let Some(ref tpl) = template
            && let Some(ref agent) = tpl.default_agent
        {
            agent.clone()
        } else {
            AgentType::Antigravity
        };

        let input_title = input.input_title.trim().to_string();
        let input_description = input.input_description.trim().to_string();
        let explicit_name = input.name.trim();
        let name = if !explicit_name.is_empty() {
            if explicit_name.chars().count() > MAX_WORKFLOW_NAME_CHARS {
                return Err(WorkflowError::InvalidInput {
                    code: "invalid_run_name",
                    message: format!(
                        "Workflow run name must be at most {MAX_WORKFLOW_NAME_CHARS} characters"
                    ),
                });
            }
            explicit_name.to_string()
        } else {
            let fallback = first_non_empty(&[
                template.as_ref().map(|t| t.name.trim()).unwrap_or(""),
                &input_title,
                &format!("Workflow {}", project_label(&project_name)),
            ]);
            truncate_chars(&fallback, MAX_WORKFLOW_NAME_CHARS)
                .trim()
                .to_string()
        };

        let auto_approve = input
            .auto_approve
            .unwrap_or_else(|| template.as_ref().is_some_and(|t| t.auto_approve));
        let task_id = input.task_id.trim().to_string();
        let feature_id = input.feature_id.trim().to_string();
        let is_feature_planning = input.is_feature_planning;
        let is_feature_spec_draft = input.is_feature_spec_draft;
        let group_id = input.group_id.trim().to_string();
        let session_title = input.session_title.trim().to_string();

        // Refresh attached session snapshot + output right before acquiring `mu` (still outside `mu`).
        if !attach_sid.is_empty() {
            self.refresh_cache(&mut cache, std::slice::from_ref(&attach_sid), true);
        }

        // Validate/normalize attachments against destination workspace before mutating state.
        let mut normalized_specs = norm_specs.clone();
        for spec in normalized_specs.iter_mut() {
            if spec.attachments.is_empty() {
                continue;
            }
            let target_workspace = if spec.kind == WorkflowStepKind::AgentPrompt {
                let sid = spec.target_session_id.trim();
                if !sid.is_empty() {
                    cache
                        .get_session(sid)
                        .map(|s| s.workspace_path.clone())
                        .filter(|p| !p.trim().is_empty())
                } else {
                    None
                }
            } else {
                None
            }
            .unwrap_or_else(|| clean_ws.clone());
            let normalized = runner.validate_and_normalize_step_attachments(
                &spec.attachments,
                &target_workspace,
                None,
            )?;
            spec.attachments = normalized;
        }
        let step_runs = step_specs_to_runs(&normalized_specs);
        let upload_ids = crate::attachments::collect_upload_attachment_ids(&normalized_specs);
        let run_id = next_run_id(now_ms);
        // Run cheap pre-checks under `mu` BEFORE creating git branches/worktrees so early
        // rejections never leak `.worktrees/ad-<run_id>-integration`.
        {
            let guard = self.lock_mu();
            if guard.closed {
                return Err(WorkflowError::RunnerUnavailable(
                    "Workflow engine is shutting down".to_string(),
                ));
            }
            let existing_runs = list_workflow_runs(&self.inner.paths, store)?;
            for existing in &existing_runs {
                if existing.id == run_id || !existing.status.is_active() {
                    continue;
                }
                if !attach_sid.is_empty() && active_run_owns_session(existing, &attach_sid) {
                    return Err(WorkflowError::Conflict {
                        code: "session_in_workflow",
                        message: format!(
                            "Session '{attach_sid}' already belongs to an active workflow ({})",
                            existing.id
                        ),
                    });
                }
                if !task_id.is_empty() && existing.task_id.trim() == task_id {
                    return Err(WorkflowError::Conflict {
                        code: "task_in_workflow",
                        message: format!(
                            "Task '{task_id}' already has an active workflow ({})",
                            existing.id
                        ),
                    });
                }
            }
            if !attach_sid.is_empty() {
                let fresh_sess =
                    cache
                        .get_session(&attach_sid)
                        .ok_or_else(|| WorkflowError::NotFound {
                            code: "session_not_found",
                            message: format!("Session '{attach_sid}' not found"),
                        })?;
                ensure_session_attachable(&fresh_sess)?;
            }
        }
        let needs_worktrees = is_dag
            && (!requested_feature_branch.is_empty()
                || normalized_specs.iter().any(|s| s.worktree_isolated));
        let (base_branch, feature_branch, created_integration) = if needs_worktrees {
            let repo_root = Path::new(&clean_ws);
            let (cur_branch, _dirty) =
                current_branch_and_dirty(repo_root).map_err(|err| WorkflowError::InvalidInput {
                    code: "git_worktree_unavailable",
                    message: format!("Cannot prepare DAG worktrees: {err}"),
                })?;
            let branch = if !requested_feature_branch.is_empty() {
                requested_feature_branch.clone()
            } else {
                let run_seg =
                    sanitize_segment(&run_id).map_err(|err| WorkflowError::InvalidInput {
                        code: "invalid_run_id",
                        message: err.to_string(),
                    })?;
                format!("feat/dag-{run_seg}")
            };
            ensure_feature_branch(repo_root, &branch).map_err(|err| {
                WorkflowError::InvalidInput {
                    code: "git_worktree_unavailable",
                    message: format!("Cannot create feature branch '{branch}': {err}"),
                }
            })?;
            let handle =
                prepare_integration_worktree(repo_root, &run_id, &branch).map_err(|err| {
                    WorkflowError::InvalidInput {
                        code: "git_worktree_unavailable",
                        message: format!("Cannot prepare integration worktree: {err}"),
                    }
                })?;
            (cur_branch, branch, Some(handle))
        } else {
            (String::new(), requested_feature_branch.clone(), None)
        };
        let pre_run = WorkflowRun {
            id: run_id.clone(),
            template_id: template.as_ref().map(|t| t.id.clone()).unwrap_or_default(),
            template_name: template
                .as_ref()
                .map(|t| t.name.clone())
                .unwrap_or_default(),
            name: name.clone(),
            node_id: node_id.clone(),
            project_name: project_name.clone(),
            workspace_path: clean_ws.clone(),
            task_id: task_id.clone(),
            feature_id,
            is_feature_planning,
            is_feature_spec_draft,
            attached_session_id: attach_sid.clone(),
            parent_session_id: parent_session_id.clone(),
            group_id: group_id.clone(),
            session_title: session_title.clone(),
            default_agent: default_agent.clone(),
            auto_approve,
            input_title: input_title.clone(),
            input_description: input_description.clone(),
            initial_output: String::new(),
            status: WorkflowRunStatus::Running,
            current_step_index: 0,
            waiting_current_turn: false,
            waiting_target_session_id: String::new(),
            current_session_id: String::new(),
            session_ids: Vec::new(),
            pause_reason: String::new(),
            error_message: String::new(),
            steps: step_runs,
            execution_policy,
            base_branch,
            feature_branch,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            finished_at_ms: None,
            ..Default::default()
        };

        let mut task_cache = TaskStatusCache::default();
        let start_res = (|| -> Result<_, WorkflowError> {
            let mut guard = self.lock_mu();
            if guard.closed {
                return Err(WorkflowError::RunnerUnavailable(
                    "Workflow engine is shutting down".to_string(),
                ));
            }
            // Re-check conflicts under mu (state may have changed since pre-check).
            let existing_runs = list_workflow_runs(&self.inner.paths, store)?;
            for existing in &existing_runs {
                if existing.id == run_id {
                    continue;
                }
                if !existing.status.is_active() {
                    continue;
                }
                if !attach_sid.is_empty() && active_run_owns_session(existing, &attach_sid) {
                    return Err(WorkflowError::Conflict {
                        code: "session_in_workflow",
                        message: format!(
                            "Session '{attach_sid}' already belongs to an active workflow ({})",
                            existing.id
                        ),
                    });
                }
                if !task_id.is_empty() && existing.task_id.trim() == task_id {
                    return Err(WorkflowError::Conflict {
                        code: "task_in_workflow",
                        message: format!(
                            "Task '{task_id}' already has an active workflow ({})",
                            existing.id
                        ),
                    });
                }
            }

            // Persist run + bind uploads atomically inside `mu` BEFORE advancing.
            // The transaction is short-lived; `advance_*` opens its own transactions
            // afterwards (`SettingsStore::with_transaction` is non-reentrant).
            // NOTE: `bind_attachments_to_workflow_run_in_tx` reports domain errors via a
            // nested `Ok(Err(_))` which would still COMMIT — convert it into an outer
            // `Err` so the whole transaction (run row + bindings) rolls back.
            let mut bind_err: Option<crate::attachments::AttachmentError> = None;
            let persist_res = store.with_transaction(|tx| {
                super::store::upsert_workflow_run_in_tx(tx, &pre_run).map_err(|e| match e {
                    WorkflowError::Storage(se) => se,
                    other => CoreError::Parse(other.to_string()),
                })?;
                match crate::attachments::bind_attachments_to_workflow_run_in_tx(
                    tx,
                    &run_id,
                    &upload_ids,
                )? {
                    Ok(()) => Ok(()),
                    Err(att_err) => {
                        bind_err = Some(att_err);
                        Err(CoreError::Parse(
                            "workflow attachment bind failed".to_string(),
                        ))
                    }
                }
            });
            if let Err(core_err) = persist_res {
                if let Some(att_err) = bind_err {
                    return Err(super::map_attachment_error_to_workflow(att_err));
                }
                return Err(WorkflowError::Storage(core_err));
            }

            let mut run = pre_run;

            if !attach_sid.is_empty() {
                let fresh_sess =
                    cache
                        .get_session(&attach_sid)
                        .ok_or_else(|| WorkflowError::NotFound {
                            code: "session_not_found",
                            message: format!("Session '{attach_sid}' not found"),
                        })?;
                ensure_session_attachable(&fresh_sess)?;
                guard.recent_sync_completed.remove(&attach_sid);
                run.current_session_id = attach_sid.clone();
                run.session_ids = vec![attach_sid.clone()];

                if fresh_sess.is_local_busy || cache.is_session_busy(&attach_sid) {
                    run.waiting_current_turn = true;
                    run.current_step_index = -1;
                    upsert_workflow_run(store, &run)?;
                    self.rebuild_auto_approve_sessions_locked(store);
                    Ok((run, None, None, auto_approve))
                } else {
                    run.initial_output =
                        extract_output_from_cache(&cache, &attach_sid, &fresh_sess.summary);
                    run.waiting_current_turn = false;
                    run.current_step_index = 0;
                    upsert_workflow_run(store, &run)?;
                    match self.advance_run_locked_with_cache(
                        &mut guard,
                        store,
                        &cache,
                        &mut task_cache,
                        &mut run,
                        now_ms,
                    ) {
                        Ok(outcome) => {
                            let (eff, pending) = split_advance_outcome(&run.id, outcome);
                            self.rebuild_auto_approve_sessions_locked(store);
                            Ok((run, eff, pending, auto_approve))
                        }
                        Err(err) => {
                            self.rollback_start_run_persistence(
                                store,
                                &run_id,
                                &upload_ids,
                                now_ms,
                            );
                            Err(err)
                        }
                    }
                }
            } else {
                upsert_workflow_run(store, &run)?;
                match self.advance_run_locked_with_cache(
                    &mut guard,
                    store,
                    &cache,
                    &mut task_cache,
                    &mut run,
                    now_ms,
                ) {
                    Ok(outcome) => {
                        let (eff, pending) = split_advance_outcome(&run.id, outcome);
                        self.rebuild_auto_approve_sessions_locked(store);
                        Ok((run, eff, pending, auto_approve))
                    }
                    Err(err) => {
                        self.rollback_start_run_persistence(store, &run_id, &upload_ids, now_ms);
                        Err(err)
                    }
                }
            }
        })();
        let (mut run_out, mut eff_opt, pending_advance, should_sweep) = match start_res {
            Ok(tuple) => tuple,
            Err(err) => {
                if let Some(handle) = created_integration {
                    let _ = remove_worktree_and_branch(Path::new(&clean_ws), &handle, false);
                }
                return Err(err);
            }
        };

        if let Some(pending) = pending_advance {
            self.finish_pending_advance(
                pending,
                now_ms,
                &mut cache,
                &mut task_cache,
                &mut run_out,
                &mut eff_opt,
            );
        }

        self.notify_state_changed();
        if should_sweep {
            self.sweep_auto_approve();
        }
        if let Some(eff) = eff_opt {
            self.execute_effects(eff);
        }
        Ok(run_out)
    }

    /// Handles a clean session turn completion and advances or wakes affected workflow runs.
    ///
    /// Returns `true` when the event was consumed by an active/paused workflow run or a waiting
    /// target queue so callers can suppress generic completion push notifications.
    pub fn handle_session_completed(&self, session_id: &str, now_ms: i64) -> bool {
        let sid = session_id.trim();
        let Some(ref store) = self.inner.settings_store else {
            return false;
        };
        if sid.is_empty() {
            return false;
        }

        if let Some(handled) = self.try_handle_dag_session_completed(sid, now_ms) {
            return handled;
        }

        let mut cache = self.new_session_cache();
        let mut task_cache = TaskStatusCache::default();
        let include_raw = self.session_needs_raw_output(store, sid);
        self.populate_cache_with_raw(&mut cache, &[sid.to_string()], true, include_raw);

        let outcome = (|| {
            for _ in 0..16 {
                let step = {
                    let mut guard = self.lock_mu();

                    if let Some(ref run) =
                        self.find_running_run_by_session_locked(&guard, store, sid)
                        && !guard.in_flight_dispatch.contains_key(&run.id)
                        && (run.waiting_current_turn
                            || valid_step_index(run).is_some_and(|idx| {
                                run.steps[idx].status == WorkflowStepStatus::Running
                                    && run.steps[idx].session_id.trim() == sid
                            }))
                    {
                        let missing = collect_missing_with_ancestors(
                            &cache,
                            &collect_run_session_ids(run),
                            false,
                        );
                        if !missing.is_empty() {
                            CompletedStep::RetryMissing {
                                missing,
                                include_raw_output: false,
                            }
                        } else if (run.is_feature_planning || run.is_feature_spec_draft)
                            && !cache.has_entry_with_raw(sid, true, true)
                        {
                            CompletedStep::RetryMissing {
                                missing: vec![sid.to_string()],
                                include_raw_output: true,
                            }
                        } else {
                            self.handle_session_completed_locked_inner(
                                &mut guard,
                                store,
                                &cache,
                                &mut task_cache,
                                sid,
                                now_ms,
                            )
                        }
                    } else {
                        self.handle_session_completed_locked_inner(
                            &mut guard,
                            store,
                            &cache,
                            &mut task_cache,
                            sid,
                            now_ms,
                        )
                    }
                };

                match step {
                    CompletedStep::RetryMissing {
                        missing,
                        include_raw_output,
                    } => {
                        if missing.is_empty() || !cache.has_runner {
                            return (false, false, None, None);
                        }
                        self.populate_cache_with_raw(
                            &mut cache,
                            &missing,
                            include_raw_output,
                            include_raw_output,
                        );
                    }
                    CompletedStep::Proceed {
                        mut consumed,
                        mut notify,
                        mut primary_eff,
                        primary_pending,
                        wake_eff,
                        wake_need_retry,
                        wake_pending,
                    } => {
                        if let Some(pending) = primary_pending {
                            if let Some(eff) = primary_eff.as_deref_mut()
                                && !eff.hook_events.is_empty()
                            {
                                self.emit_hook_events(std::mem::take(&mut eff.hook_events));
                            }
                            if let Some((_, extra)) = self.resolve_pending_advance(
                                pending,
                                now_ms,
                                &mut cache,
                                &mut task_cache,
                            ) {
                                let eff = primary_eff
                                    .get_or_insert_with(|| Box::new(AdvanceEffects::default()));
                                append_effects(eff, extra);
                            }
                        }

                        let mut wake_eff_out = wake_eff;
                        if let Some(missing) = wake_need_retry {
                            self.populate_cache(&mut cache, &missing, false);
                            let (woke_loop, loop_eff) =
                                self.wake_waiting_target_loop(sid, now_ms, &mut cache);
                            if woke_loop {
                                consumed = true;
                                notify = true;
                                let eff = wake_eff_out
                                    .get_or_insert_with(|| Box::new(AdvanceEffects::default()));
                                append_effects(eff, loop_eff);
                            }
                        } else if let Some(pending) = wake_pending {
                            if let Some(eff) = wake_eff_out.as_deref_mut()
                                && !eff.hook_events.is_empty()
                            {
                                self.emit_hook_events(std::mem::take(&mut eff.hook_events));
                            }
                            if let Some((_, extra)) = self.resolve_pending_advance(
                                pending,
                                now_ms,
                                &mut cache,
                                &mut task_cache,
                            ) {
                                let eff = wake_eff_out
                                    .get_or_insert_with(|| Box::new(AdvanceEffects::default()));
                                append_effects(eff, extra);
                            }
                        }

                        return (consumed, notify, primary_eff, wake_eff_out);
                    }
                }
            }
            (false, false, None, None)
        })();

        let (consumed, notify, primary_eff, wake_eff) = outcome;
        if notify {
            self.notify_state_changed();
        }
        if let Some(eff) = primary_eff {
            self.execute_effects(*eff);
        }
        if let Some(eff) = wake_eff {
            self.execute_effects(*eff);
        }
        consumed
    }

    fn handle_session_completed_locked_inner(
        &self,
        guard: &mut EngineState,
        store: &SettingsStore,
        cache: &RunnerSessionCache,
        task_cache: &mut TaskStatusCache,
        sid: &str,
        now_ms: i64,
    ) -> CompletedStep {
        let mut primary_eff: Option<AdvanceEffects> = None;
        let mut primary_pending: Option<PendingAdvance> = None;
        let mut handled_primary = false;
        let mut consumed_event = false;

        if let Some(in_flight) = guard
            .in_flight_dispatch
            .values_mut()
            .find(|d| d.session_id.trim() == sid)
        {
            if in_flight.is_feature_planning && !cache.has_entry_with_raw(sid, true, true) {
                return CompletedStep::RetryMissing {
                    missing: vec![sid.to_string()],
                    include_raw_output: true,
                };
            }
            let fallback = cache.session_summary(sid);
            let output = extract_output_from_cache(cache, sid, &fallback);
            let raw_output = in_flight
                .is_feature_planning
                .then(|| extract_raw_output_from_cache(cache, sid, &fallback));
            in_flight.early_completed = true;
            in_flight.early_completed_output = Some(output);
            in_flight.early_completed_raw_output = raw_output;
            consumed_event = true;
        } else if let Some(mut run) = self.find_running_run_by_session_locked(guard, store, sid) {
            consumed_event = true;
            if run.waiting_current_turn {
                let fallback = cache.session_summary(sid);
                run.waiting_current_turn = false;
                run.initial_output = extract_output_from_cache(cache, sid, &fallback);
                run.current_step_index = 0;
                run.updated_at_ms = now_ms;
                let _ = upsert_workflow_run(store, &run);
                handled_primary = true;
                let outcome = self.advance_after_event_locked_with_cache(
                    guard, store, cache, task_cache, &mut run, now_ms,
                );
                let (eff, pending) = split_advance_outcome(&run.id, outcome);
                primary_eff = eff;
                primary_pending = pending;
            } else if let Some(idx) = valid_step_index(&run)
                && run.steps[idx].status == WorkflowStepStatus::Running
                && run.steps[idx].session_id.trim() == sid
            {
                if (run.is_feature_planning || run.is_feature_spec_draft)
                    && !cache.has_entry_with_raw(sid, true, true)
                {
                    return CompletedStep::RetryMissing {
                        missing: vec![sid.to_string()],
                        include_raw_output: true,
                    };
                }
                let fallback = cache.session_summary(sid);
                let (output, hook_output) =
                    extract_step_outputs_from_cache(cache, &run, sid, &fallback);
                let completed_ev = complete_step_with_hook_output_locked(
                    &mut run,
                    idx,
                    output,
                    hook_output,
                    now_ms,
                );
                let _ = upsert_workflow_run(store, &run);
                handled_primary = true;
                let outcome = self.advance_after_event_locked_with_cache(
                    guard, store, cache, task_cache, &mut run, now_ms,
                );
                let (eff, pending) = split_advance_outcome(&run.id, outcome);
                let mut combined = AdvanceEffects {
                    hook_events: vec![completed_ev],
                    ..AdvanceEffects::default()
                };
                if let Some(e) = eff {
                    append_effects(&mut combined, e);
                }
                primary_eff = Some(combined);
                primary_pending = pending;
            }
        } else if consume_recent_sync_completed_locked(guard, sid) {
            consumed_event = true;
        } else if let Some(mut paused_run) =
            self.find_paused_run_with_running_step_locked(store, sid)
        {
            if paused_run.waiting_current_turn && paused_run.current_session_id.trim() == sid {
                let fallback = cache.session_summary(sid);
                paused_run.waiting_current_turn = false;
                paused_run.initial_output = extract_output_from_cache(cache, sid, &fallback);
                paused_run.current_step_index = 0;
                paused_run.updated_at_ms = now_ms;
                let _ = upsert_workflow_run(store, &paused_run);
                handled_primary = true;
                consumed_event = true;
            } else if let Some(idx) = valid_step_index(&paused_run) {
                if (paused_run.is_feature_planning || paused_run.is_feature_spec_draft)
                    && !cache.has_entry_with_raw(sid, true, true)
                {
                    return CompletedStep::RetryMissing {
                        missing: vec![sid.to_string()],
                        include_raw_output: true,
                    };
                }
                let fallback = cache.session_summary(sid);
                let (output, hook_output) =
                    extract_step_outputs_from_cache(cache, &paused_run, sid, &fallback);
                let completed_ev = complete_step_with_hook_output_locked(
                    &mut paused_run,
                    idx,
                    output,
                    hook_output,
                    now_ms,
                );
                let _ = upsert_workflow_run(store, &paused_run);
                primary_eff = Some(AdvanceEffects {
                    hook_events: vec![completed_ev],
                    ..AdvanceEffects::default()
                });
                handled_primary = true;
                consumed_event = true;
            }
        }

        let mut woke = false;
        let mut wake_eff: Option<AdvanceEffects> = None;
        let mut wake_need_retry: Option<Vec<String>> = None;
        let mut wake_pending: Option<PendingAdvance> = None;

        match self
            .wake_waiting_target_run_locked_with_cache(guard, store, cache, task_cache, sid, now_ms)
        {
            WakeOutcome::None => {}
            WakeOutcome::Woke(eff) => {
                woke = true;
                consumed_event = true;
                wake_eff = Some(eff);
            }
            WakeOutcome::NeedSessionInfo(missing) => {
                wake_need_retry = Some(missing);
            }
            WakeOutcome::NeedRunAdvance {
                pending,
                effects_so_far,
                ..
            } => {
                woke = true;
                consumed_event = true;
                wake_eff = Some(effects_so_far);
                wake_pending = Some(pending);
            }
        }

        if !consumed_event
            && !handled_primary
            && wake_need_retry.is_none()
            && has_pending_new_session_dispatch(guard)
        {
            let need_raw = has_pending_new_session_planning_dispatch(guard);
            if need_raw && !cache.has_entry_with_raw(sid, true, true) {
                return CompletedStep::RetryMissing {
                    missing: vec![sid.to_string()],
                    include_raw_output: true,
                };
            }
            let fallback = cache.session_summary(sid);
            let output = extract_output_from_cache(cache, sid, &fallback);
            let raw_output = need_raw.then(|| extract_raw_output_from_cache(cache, sid, &fallback));
            prune_early_unmatched_locked(guard);
            guard.early_unmatched_events.insert(
                sid.to_string(),
                (
                    Instant::now(),
                    EarlySessionEvent::Completed { output, raw_output },
                ),
            );
            // Leave `consumed_event = false` until the pending new-session handshake claims this ID.
        }

        let notify = handled_primary || woke;
        if notify {
            self.rebuild_auto_approve_sessions_locked(store);
        }

        CompletedStep::Proceed {
            consumed: consumed_event,
            notify,
            primary_eff: primary_eff.map(Box::new),
            primary_pending,
            wake_eff: wake_eff.map(Box::new),
            wake_need_retry,
            wake_pending,
        }
    }

    /// Handles an error reported on `session_id`, pausing `waiting_current_turn` / queued waiters
    /// and failing any active step on `session_id`.
    pub fn handle_session_error(&self, session_id: &str, error_msg: &str, now_ms: i64) -> bool {
        let sid = session_id.trim();
        let Some(ref store) = self.inner.settings_store else {
            return false;
        };
        if sid.is_empty() {
            return false;
        }
        if let Some(handled) = self.try_handle_dag_session_error(sid, error_msg, now_ms) {
            return handled;
        }
        let mut cache = self.new_session_cache();
        self.populate_cache(&mut cache, &[sid.to_string()], true);

        let err_msg = {
            let trimmed = error_msg.trim();
            if trimmed.is_empty() {
                let fallback = cache.session_summary(sid);
                first_non_empty(&[&fallback, ERR_MSG_SESSION_ERROR])
            } else {
                trimmed.to_string()
            }
        };

        let (consumed, changed, pushes, hook_events) = {
            let mut guard = self.lock_mu();
            let mut pushes = Vec::new();
            let mut hook_events = Vec::new();
            let mut changed = false;
            let mut consumed_event = false;

            if let Some(in_flight) = guard
                .in_flight_dispatch
                .values_mut()
                .find(|d| d.session_id.trim() == sid)
            {
                in_flight.early_error = Some(err_msg.clone());
                consumed_event = true;
            } else if let Some(mut run) =
                self.find_running_run_by_session_locked(&guard, store, sid)
            {
                consumed_event = true;
                if run.waiting_current_turn {
                    let fallback = cache.session_summary(sid);
                    run.waiting_current_turn = false;
                    run.initial_output = extract_output_from_cache(&cache, sid, &fallback);
                    run.current_step_index = 0;
                    run.status = WorkflowRunStatus::Paused;
                    run.pause_reason = PAUSE_REASON_TURN_ERROR.to_string();
                    run.updated_at_ms = now_ms;
                    if upsert_workflow_run(store, &run).is_ok() {
                        pushes.push(build_pause_push_alert(&run));
                        changed = true;
                    }
                } else if let Some(idx) = valid_step_index(&run)
                    && run.steps[idx].status == WorkflowStepStatus::Running
                    && run.steps[idx].session_id.trim() == sid
                {
                    let (alert, events) = fail_step_and_run_locked(&mut run, idx, &err_msg, now_ms);
                    if upsert_workflow_run(store, &run).is_ok() {
                        pushes.push(alert);
                        hook_events.extend(events);
                        changed = true;
                    }
                }
            }

            let mut waiter_pushes =
                self.pause_waiting_target_runs_locked(store, sid, PAUSE_REASON_TURN_ERROR, now_ms);
            if !waiter_pushes.is_empty() {
                pushes.append(&mut waiter_pushes);
                changed = true;
                consumed_event = true;
            }

            if !consumed_event && has_pending_new_session_dispatch(&guard) {
                prune_early_unmatched_locked(&mut guard);
                guard.early_unmatched_events.insert(
                    sid.to_string(),
                    (Instant::now(), EarlySessionEvent::Error(err_msg)),
                );
            }

            if changed {
                self.rebuild_auto_approve_sessions_locked(store);
            }
            (consumed_event, changed, pushes, hook_events)
        };

        if changed {
            self.notify_state_changed();
        }
        self.emit_hook_events(hook_events);
        for alert in pushes {
            self.send_push(alert);
        }
        consumed
    }

    /// Handles a manual stop on `session_id`, pausing `waiting_current_turn`, active running
    /// steps (even on paused runs), and any queued target waiters.
    pub fn handle_session_stopped(&self, session_id: &str, now_ms: i64) -> bool {
        let sid = session_id.trim();
        let Some(ref store) = self.inner.settings_store else {
            return false;
        };
        if sid.is_empty() {
            return false;
        }

        if let Some(handled) = self.try_handle_dag_session_stopped(sid, now_ms) {
            return handled;
        }

        let (consumed, changed) = {
            let mut guard = self.lock_mu();
            guard.recent_sync_completed.remove(sid);
            let mut changed = false;
            let mut consumed_event = false;

            if let Some(mut run) = self.find_active_run_for_stop_locked(&guard, store, sid) {
                consumed_event = true;
                if let Some(in_flight) = guard.in_flight_dispatch.get_mut(&run.id) {
                    if in_flight.session_id.trim() == sid {
                        in_flight.early_stopped = true;
                    }
                } else if run.status == WorkflowRunStatus::Running && run.waiting_current_turn {
                    run.status = WorkflowRunStatus::Paused;
                    run.pause_reason = PAUSE_REASON_TURN_STOPPED.to_string();
                    run.updated_at_ms = now_ms;
                    if upsert_workflow_run(store, &run).is_ok() {
                        changed = true;
                    }
                } else if !run.waiting_current_turn
                    && let Some(idx) = valid_step_index(&run)
                    && run.steps[idx].status == WorkflowStepStatus::Running
                    && run.steps[idx].session_id.trim() == sid
                {
                    run.steps[idx].status = WorkflowStepStatus::Failed;
                    run.steps[idx].error_message = ERR_MSG_MANUAL_STOP.to_string();
                    run.steps[idx].finished_at_ms = Some(now_ms);
                    run.status = WorkflowRunStatus::Paused;
                    run.pause_reason = PAUSE_REASON_MANUAL_STOP.to_string();
                    run.error_message.clear();
                    run.updated_at_ms = now_ms;
                    if upsert_workflow_run(store, &run).is_ok() {
                        changed = true;
                    }
                }
            }

            let waiter_pushes = self.pause_waiting_target_runs_locked(
                store,
                sid,
                PAUSE_REASON_TURN_STOPPED,
                now_ms,
            );
            if !waiter_pushes.is_empty() {
                changed = true;
                consumed_event = true;
            }

            if !consumed_event && has_pending_new_session_dispatch(&guard) {
                prune_early_unmatched_locked(&mut guard);
                guard.early_unmatched_events.insert(
                    sid.to_string(),
                    (Instant::now(), EarlySessionEvent::Stopped),
                );
            }

            if changed {
                self.rebuild_auto_approve_sessions_locked(store);
            }
            (consumed_event, changed)
        };

        if changed {
            self.notify_state_changed();
        }
        consumed
    }

    /// Returns `true` when `session_id` is currently executing an active `agent_prompt` step.
    pub fn is_session_locked_by_running_step(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        let Some(ref store) = self.inner.settings_store else {
            return false;
        };
        if sid.is_empty() {
            return false;
        }
        let _guard = self.lock_mu();
        let Ok(runs) = list_workflow_runs(&self.inner.paths, store) else {
            return false;
        };
        runs.iter().any(|run| {
            run.status == WorkflowRunStatus::Running
                && !run.waiting_current_turn
                && run.waiting_target_session_id.trim().is_empty()
                && ((is_dag_run(run)
                    && run.steps.iter().any(|st| {
                        matches!(
                            st.spec.kind,
                            WorkflowStepKind::AgentPrompt | WorkflowStepKind::EvaluateResult
                        ) && st.status == WorkflowStepStatus::Running
                            && st.session_id.trim() == sid
                    }))
                    || (run.current_session_id.trim() == sid
                        && valid_step_index(run).is_some_and(|idx| {
                            let st = &run.steps[idx];
                            st.spec.kind == WorkflowStepKind::AgentPrompt
                                && st.status == WorkflowStepStatus::Running
                                && st.session_id.trim() == sid
                        })))
        })
    }

    /// Returns `true` when any active (`Running | WaitingCheckpoint | Paused`) workflow run
    /// references `session_id`.
    pub fn has_active_run_for_session(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        let Some(ref store) = self.inner.settings_store else {
            return false;
        };
        if sid.is_empty() {
            return false;
        }
        let _guard = self.lock_mu();
        let Ok(runs) = list_workflow_runs(&self.inner.paths, store) else {
            return false;
        };
        runs.iter()
            .any(|run| run.status.is_active() && workflow_run_references_session(run, sid))
    }

    /// Returns the lowest step index eligible for live step editing on `run`.
    pub fn find_editable_step_start_index(run: &WorkflowRun) -> usize {
        find_editable_step_start_index(run)
    }

    /// Joins all currently spawned and chained background dispatch worker threads (test helper).
    pub fn wait_dispatches_for_test(&self) {
        self.join_all_workers();
    }

    /// Marks the engine closed and joins all outstanding background dispatch workers.
    pub fn shutdown(&self) {
        {
            let mut guard = self.lock_mu();
            guard.closed = true;
        }
        self.join_all_workers();
    }

    fn join_all_workers(&self) {
        loop {
            let handles = {
                let mut guard = self.lock_mu();
                std::mem::take(&mut guard.workers)
            };
            if handles.is_empty() {
                break;
            }
            for handle in handles {
                let _ = handle.join();
            }
        }
    }

    pub(crate) fn lock_mu(&self) -> MutexGuard<'_, EngineState> {
        self.inner
            .mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn require_store(&self) -> Result<&Arc<SettingsStore>, WorkflowError> {
        self.inner.settings_store.as_ref().ok_or_else(|| {
            WorkflowError::Storage(CoreError::Sqlite(
                "workflow settings store is not configured".to_string(),
            ))
        })
    }

    pub(crate) fn require_runner(&self) -> Result<&Arc<dyn WorkflowSessionRunner>, WorkflowError> {
        self.inner.runner.as_ref().ok_or_else(|| {
            WorkflowError::RunnerUnavailable("Workflow session runner unavailable".to_string())
        })
    }

    pub(crate) fn notify_state_changed(&self) {
        if let Some(ref notifier) = self.inner.notifier {
            notifier.on_state_changed();
        }
    }

    pub(crate) fn send_push(&self, alert: WorkflowPushAlert) {
        if let Some(ref notifier) = self.inner.notifier {
            notifier.on_push(alert);
        }
    }

    pub(crate) fn sweep_auto_approve(&self) {
        if let Some(ref notifier) = self.inner.notifier {
            notifier.sweep_auto_approve_for_run();
        }
    }

    pub(crate) fn rebuild_auto_approve_sessions_locked(&self, store: &SettingsStore) {
        let mut sessions = HashSet::new();
        if let Ok(runs) = list_workflow_runs(&self.inner.paths, store) {
            for run in runs {
                if !run.status.is_active() || !run.auto_approve {
                    continue;
                }
                let cur = run.current_session_id.trim();
                if !cur.is_empty() {
                    sessions.insert(cur.to_string());
                }
                for sid in &run.session_ids {
                    let trimmed = sid.trim();
                    if !trimmed.is_empty() {
                        sessions.insert(trimmed.to_string());
                    }
                }
            }
        }
        let mut write_guard = self
            .inner
            .auto_approve_sessions
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *write_guard = sessions;
    }

    pub(crate) fn new_session_cache(&self) -> RunnerSessionCache {
        RunnerSessionCache::new(self.inner.runner.is_some())
    }

    pub(crate) fn populate_cache(
        &self,
        cache: &mut RunnerSessionCache,
        ids: &[String],
        include_output: bool,
    ) {
        self.populate_cache_inner(cache, ids, include_output, false, false);
    }

    pub(crate) fn populate_cache_with_raw(
        &self,
        cache: &mut RunnerSessionCache,
        ids: &[String],
        include_output: bool,
        include_raw_output: bool,
    ) {
        self.populate_cache_inner(cache, ids, include_output, include_raw_output, false);
    }

    pub(crate) fn refresh_cache(
        &self,
        cache: &mut RunnerSessionCache,
        ids: &[String],
        include_output: bool,
    ) {
        self.populate_cache_inner(cache, ids, include_output, false, true);
    }

    fn session_needs_raw_output(&self, store: &SettingsStore, sid: &str) -> bool {
        let guard = self.lock_mu();
        if guard.in_flight_dispatch.values().any(|d| {
            d.is_feature_planning && (d.session_id.trim().is_empty() || d.session_id.trim() == sid)
        }) || guard.dag_in_flight.values().any(|d| {
            d.is_feature_planning && (d.session_id.trim().is_empty() || d.session_id.trim() == sid)
        }) {
            return true;
        }
        list_workflow_runs(&self.inner.paths, store)
            .ok()
            .is_some_and(|runs| {
                runs.iter().any(|r| {
                    (r.is_feature_planning || r.is_feature_spec_draft)
                        && r.status.is_active()
                        && workflow_run_references_session(r, sid)
                })
            })
    }

    fn populate_cache_inner(
        &self,
        cache: &mut RunnerSessionCache,
        ids: &[String],
        include_output: bool,
        include_raw_output: bool,
        force_refresh: bool,
    ) {
        let Some(ref runner) = self.inner.runner else {
            return;
        };
        for raw in ids {
            let mut cur = raw.trim().to_string();
            let mut cur_need_output = include_output;
            let mut cur_need_raw = include_raw_output;
            let mut visited = HashSet::new();
            for _ in 0..32 {
                if cur.is_empty() || !visited.insert(cur.clone()) {
                    break;
                }
                let already_present = cache.entries.contains_key(&cur);
                let missing_output =
                    cur_need_output && cache.entries.get(&cur).is_some_and(|e| e.output.is_none());
                let missing_raw = cur_need_raw
                    && cache
                        .entries
                        .get(&cur)
                        .is_some_and(|e| e.raw_output.is_none());
                if force_refresh || !already_present || missing_output || missing_raw {
                    let sess = runner.get_session(&cur);
                    let is_busy = runner.is_session_busy(&cur);
                    let output = if cur_need_output {
                        Some(runner.extract_session_output(&cur))
                    } else {
                        cache.entries.get(&cur).and_then(|e| e.output.clone())
                    };
                    let raw_output = if cur_need_raw {
                        Some(runner.extract_session_output_raw(&cur))
                    } else {
                        cache.entries.get(&cur).and_then(|e| e.raw_output.clone())
                    };
                    let next_parent = sess
                        .as_ref()
                        .map(|s| s.parent_session_id.trim().to_string())
                        .unwrap_or_default();
                    cache.entries.insert(
                        cur.clone(),
                        CachedSessionInfo {
                            session: sess,
                            is_busy,
                            output,
                            raw_output,
                        },
                    );
                    cur = next_parent;
                } else {
                    cur = cache
                        .entries
                        .get(&cur)
                        .and_then(|e| e.session.as_ref())
                        .map(|s| s.parent_session_id.trim().to_string())
                        .unwrap_or_default();
                }
                cur_need_output = false;
                cur_need_raw = false;
            }
        }
    }

    pub(crate) fn advance_persisted_run_loop(
        &self,
        run_id: &str,
        now_ms: i64,
        cache: &mut RunnerSessionCache,
        task_cache: &mut TaskStatusCache,
    ) -> Option<(WorkflowRun, AdvanceEffects)> {
        const MAX_SESSION_RETRIES: usize = 16;
        const MAX_TASK_STATUS_CALLS: usize = 64;

        let store = self.inner.settings_store.as_ref()?;
        let mut accumulated = AdvanceEffects::default();
        let mut session_retries = 0usize;
        let mut task_status_calls = 0usize;

        loop {
            enum LoopStep {
                Done(Box<WorkflowRun>),
                NeedIds(Vec<String>),
                ApplyTaskStatus(TaskStatusKey),
            }

            let step = {
                let mut guard = self.lock_mu();
                if guard.closed {
                    return None;
                }
                let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                    return None;
                };
                if run.status != WorkflowRunStatus::Running {
                    return Some((run, accumulated));
                }
                match self.advance_after_event_locked_with_cache(
                    &mut guard, store, cache, task_cache, &mut run, now_ms,
                ) {
                    AdvanceOutcome::Ready(eff) => {
                        append_effects(&mut accumulated, eff);
                        self.rebuild_auto_approve_sessions_locked(store);
                        LoopStep::Done(Box::new(run))
                    }
                    AdvanceOutcome::NeedSessionInfo(missing) => LoopStep::NeedIds(missing),
                    AdvanceOutcome::ApplyTaskStatus {
                        run_id,
                        step_index,
                        feature_id,
                        task_id,
                        target_status,
                    } => LoopStep::ApplyTaskStatus(TaskStatusKey {
                        run_id,
                        step_index,
                        feature_id,
                        task_id,
                        target_status,
                    }),
                }
            };

            match step {
                LoopStep::Done(run) => return Some((*run, accumulated)),
                LoopStep::NeedIds(missing) => {
                    session_retries = session_retries.saturating_add(1);
                    if session_retries > MAX_SESSION_RETRIES
                        || missing.is_empty()
                        || !cache.has_runner
                    {
                        return None;
                    }
                    self.populate_cache(cache, &missing, false);
                }
                LoopStep::ApplyTaskStatus(req) => {
                    task_status_calls = task_status_calls.saturating_add(1);
                    if task_status_calls > MAX_TASK_STATUS_CALLS {
                        return None;
                    }
                    if !accumulated.hook_events.is_empty() {
                        self.emit_hook_events(std::mem::take(&mut accumulated.hook_events));
                    }
                    self.apply_task_status_to_cache(task_cache, req, now_ms);
                }
            }
        }
    }

    pub(crate) fn wake_waiting_target_loop(
        &self,
        session_id: &str,
        now_ms: i64,
        cache: &mut RunnerSessionCache,
    ) -> (bool, AdvanceEffects) {
        const MAX_SESSION_RETRIES: usize = 16;
        const MAX_TASK_STATUS_CALLS: usize = 64;

        let Some(ref store) = self.inner.settings_store else {
            return (false, AdvanceEffects::default());
        };
        let sid = session_id.trim();
        if sid.is_empty() {
            return (false, AdvanceEffects::default());
        }

        if cache.has_runner && !cache.contains(sid) {
            self.populate_cache(cache, &[sid.to_string()], false);
        }

        let mut task_cache = TaskStatusCache::default();
        let mut pending_run_advance: Option<String> = None;
        let mut wake_eff = AdvanceEffects::default();
        let mut woke = false;
        let mut session_retries = 0usize;
        let mut task_status_calls = 0usize;

        loop {
            enum WakeStep {
                Done,
                NeedWakeIds(Vec<String>),
                NeedRunAdvance(String, PendingAdvance),
            }

            let step = {
                let mut guard = self.lock_mu();
                if guard.closed {
                    return (woke, wake_eff);
                }
                if let Some(ref rid) = pending_run_advance {
                    if let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, rid)
                        && run.status == WorkflowRunStatus::Running
                    {
                        match self.advance_after_event_locked_with_cache(
                            &mut guard,
                            store,
                            cache,
                            &mut task_cache,
                            &mut run,
                            now_ms,
                        ) {
                            AdvanceOutcome::Ready(eff) => {
                                append_effects(&mut wake_eff, eff);
                                self.rebuild_auto_approve_sessions_locked(store);
                                WakeStep::Done
                            }
                            other => {
                                let (_, pending) = split_advance_outcome(rid, other);
                                match pending {
                                    Some(p) => WakeStep::NeedRunAdvance(rid.clone(), p),
                                    None => WakeStep::Done,
                                }
                            }
                        }
                    } else {
                        self.rebuild_auto_approve_sessions_locked(store);
                        WakeStep::Done
                    }
                } else {
                    match self.wake_waiting_target_run_locked_with_cache(
                        &mut guard,
                        store,
                        cache,
                        &mut task_cache,
                        sid,
                        now_ms,
                    ) {
                        WakeOutcome::None => WakeStep::Done,
                        WakeOutcome::Woke(eff) => {
                            woke = true;
                            append_effects(&mut wake_eff, eff);
                            self.rebuild_auto_approve_sessions_locked(store);
                            WakeStep::Done
                        }
                        WakeOutcome::NeedSessionInfo(missing) => WakeStep::NeedWakeIds(missing),
                        WakeOutcome::NeedRunAdvance {
                            run_id,
                            pending,
                            effects_so_far,
                        } => {
                            woke = true;
                            append_effects(&mut wake_eff, effects_so_far);
                            self.rebuild_auto_approve_sessions_locked(store);
                            WakeStep::NeedRunAdvance(run_id, pending)
                        }
                    }
                }
            };

            match step {
                WakeStep::Done => return (woke, wake_eff),
                WakeStep::NeedWakeIds(missing) => {
                    session_retries = session_retries.saturating_add(1);
                    if session_retries > MAX_SESSION_RETRIES
                        || missing.is_empty()
                        || !cache.has_runner
                    {
                        return (woke, wake_eff);
                    }
                    self.populate_cache(cache, &missing, false);
                }
                WakeStep::NeedRunAdvance(rid, pending) => {
                    match pending {
                        PendingAdvance::SessionInfo { missing, .. } => {
                            session_retries = session_retries.saturating_add(1);
                            if session_retries > MAX_SESSION_RETRIES
                                || missing.is_empty()
                                || !cache.has_runner
                            {
                                return (woke, wake_eff);
                            }
                            self.populate_cache(cache, &missing, false);
                        }
                        PendingAdvance::TaskStatus(req) => {
                            task_status_calls = task_status_calls.saturating_add(1);
                            if task_status_calls > MAX_TASK_STATUS_CALLS {
                                return (woke, wake_eff);
                            }
                            if !wake_eff.hook_events.is_empty() {
                                self.emit_hook_events(std::mem::take(&mut wake_eff.hook_events));
                            }
                            self.apply_task_status_to_cache(&mut task_cache, *req, now_ms);
                        }
                    }
                    pending_run_advance = Some(rid);
                }
            }
        }
    }

    /// Advances `run` across synchronous steps until it completes, stops at a checkpoint/waiter,
    /// prepares an asynchronous `DispatchJob`, asks for uncached session info (`NeedSessionInfo`),
    /// or asks the outer loop to invoke `WorkflowTaskHook::on_update_task_status` (`ApplyTaskStatus`).
    /// Caller MUST hold `self.inner.mu` and NEVER invoke `WorkflowSessionRunner` or `WorkflowTaskHook`
    /// inside this block.
    pub(crate) fn advance_run_locked_with_cache(
        &self,
        guard: &mut EngineState,
        store: &SettingsStore,
        cache: &RunnerSessionCache,
        task_cache: &mut TaskStatusCache,
        run: &mut WorkflowRun,
        now_ms: i64,
    ) -> Result<AdvanceOutcome, WorkflowError> {
        let mut eff = AdvanceEffects::default();

        if is_dag_run(run) {
            if run.status == WorkflowRunStatus::Running && !run.waiting_current_turn {
                eff.dag = Some(Box::new(DagAdvanceEffects {
                    dag_schedule: Some((run.id.clone(), now_ms)),
                    eval_job: None,
                    script_job: None,
                }));
            }
            return Ok(AdvanceOutcome::Ready(eff));
        }

        loop {
            if run.status != WorkflowRunStatus::Running
                || run.waiting_current_turn
                || !run.waiting_target_session_id.trim().is_empty()
            {
                return Ok(AdvanceOutcome::Ready(eff));
            }
            if run.current_step_index < 0 {
                return Ok(AdvanceOutcome::Ready(eff));
            }
            let idx = run.current_step_index as usize;
            if idx >= run.steps.len() {
                run.status = WorkflowRunStatus::Completed;
                run.pause_reason.clear();
                run.error_message.clear();
                run.updated_at_ms = now_ms;
                run.finished_at_ms = Some(now_ms);
                upsert_workflow_run(store, run)?;
                eff.pushes.push(build_completed_push_alert(run));
                eff.hook_events.push(run_terminal_hook_event(run, now_ms));
                eff.cleanup_run_ids.push(run.id.clone());
                return Ok(AdvanceOutcome::Ready(eff));
            }

            let step_status = run.steps[idx].status;
            if matches!(
                step_status,
                WorkflowStepStatus::Completed | WorkflowStepStatus::Skipped
            ) {
                run.current_step_index = run.current_step_index.saturating_add(1);
                continue;
            }

            let step_kind = run.steps[idx].spec.kind;
            match step_kind {
                WorkflowStepKind::UpdateTaskStatus => {
                    let key = TaskStatusKey {
                        run_id: run.id.clone(),
                        step_index: idx,
                        feature_id: run.feature_id.clone(),
                        task_id: effective_step_task_id(run, idx),
                        target_status: run.steps[idx].spec.target_status.clone(),
                    };
                    let Some(hook_res) = task_cache.take(&key) else {
                        return Ok(AdvanceOutcome::ApplyTaskStatus {
                            run_id: key.run_id,
                            step_index: key.step_index,
                            feature_id: key.feature_id,
                            task_id: key.task_id,
                            target_status: key.target_status,
                        });
                    };
                    match hook_res {
                        Ok(true) => {
                            let step = &mut run.steps[idx];
                            step.started_at_ms = Some(now_ms);
                            step.finished_at_ms = Some(now_ms);
                            step.error_message.clear();
                            step.note.clear();
                            step.status = WorkflowStepStatus::Completed;
                            run.current_step_index = run.current_step_index.saturating_add(1);
                            run.updated_at_ms = now_ms;
                            upsert_workflow_run(store, run)?;
                            continue;
                        }
                        Ok(false) => {
                            let step = &mut run.steps[idx];
                            step.started_at_ms = Some(now_ms);
                            step.finished_at_ms = Some(now_ms);
                            step.error_message.clear();
                            step.status = WorkflowStepStatus::Skipped;
                            step.note = NOTE_NO_LINKED_TASK.to_string();
                            run.current_step_index = run.current_step_index.saturating_add(1);
                            run.updated_at_ms = now_ms;
                            upsert_workflow_run(store, run)?;
                            continue;
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            let (alert, events) = fail_step_and_run_locked(run, idx, &msg, now_ms);
                            upsert_workflow_run(store, run)?;
                            eff.pushes.push(alert);
                            eff.hook_events.extend(events);
                            return Ok(AdvanceOutcome::Ready(eff));
                        }
                    }
                }
                WorkflowStepKind::Checkpoint => {
                    let step = &mut run.steps[idx];
                    step.status = WorkflowStepStatus::Waiting;
                    if step.started_at_ms.is_none() {
                        step.started_at_ms = Some(now_ms);
                    }
                    step.finished_at_ms = None;
                    step.error_message.clear();
                    run.status = WorkflowRunStatus::WaitingCheckpoint;
                    run.pause_reason.clear();
                    run.updated_at_ms = now_ms;
                    upsert_workflow_run(store, run)?;
                    eff.pushes.push(build_checkpoint_push_alert(run, idx));
                    return Ok(AdvanceOutcome::Ready(eff));
                }
                WorkflowStepKind::EvaluateResult => {
                    let step = &mut run.steps[idx];
                    step.status = WorkflowStepStatus::Running;
                    step.attempts = step.attempts.saturating_add(1);
                    step.started_at_ms = Some(now_ms);
                    step.finished_at_ms = None;
                    step.error_message.clear();
                    run.updated_at_ms = now_ms;
                    upsert_workflow_run(store, run)?;
                    eff.dag = Some(Box::new(DagAdvanceEffects {
                        dag_schedule: None,
                        eval_job: Some((run.id.clone(), idx, now_ms)),
                        script_job: None,
                    }));
                    return Ok(AdvanceOutcome::Ready(eff));
                }
                WorkflowStepKind::RunScript => {
                    let step = &mut run.steps[idx];
                    step.status = WorkflowStepStatus::Running;
                    step.attempts = step.attempts.saturating_add(1);
                    step.started_at_ms = Some(now_ms);
                    step.finished_at_ms = None;
                    step.error_message.clear();
                    run.updated_at_ms = now_ms;
                    upsert_workflow_run(store, run)?;
                    eff.dag = Some(Box::new(DagAdvanceEffects {
                        dag_schedule: None,
                        eval_job: None,
                        script_job: Some((run.id.clone(), idx, now_ms)),
                    }));
                    return Ok(AdvanceOutcome::Ready(eff));
                }
                WorkflowStepKind::AgentPrompt => {
                    if !cache.has_runner {
                        let (alert, events) = fail_step_and_run_locked(
                            run,
                            idx,
                            "Workflow session runner unavailable",
                            now_ms,
                        );
                        upsert_workflow_run(store, run)?;
                        eff.pushes.push(alert);
                        eff.hook_events.extend(events);
                        return Ok(AdvanceOutcome::Ready(eff));
                    }

                    let retry_note = run.steps[idx].pending_retry_note.clone();
                    let rendered = render_step_prompt(run, idx, &retry_note);

                    let explicit_agent = run.steps[idx].spec.agent_type.clone();
                    let effective_agent = explicit_agent
                        .clone()
                        .unwrap_or_else(|| run.default_agent.clone());

                    let mut dispatch_workspace = run.workspace_path.clone();
                    let step_snapshot = run.steps[idx].clone();
                    let mode: DispatchMode;
                    let target_session_id: String;
                    let mut park_wait_note: Option<(String, String)> = None;

                    if step_snapshot.spec.session_mode == Some(WorkflowSessionMode::Existing)
                        && step_snapshot.pending_retry_mode != Some(WorkflowRetrySessionMode::New)
                    {
                        let target_id = step_snapshot.spec.target_session_id.trim();
                        if target_id.is_empty() {
                            run.steps[idx].rendered_prompt = rendered;
                            let (alert, events) = fail_step_and_run_locked(
                                run,
                                idx,
                                ERR_MSG_MISSING_TARGET_SESSION,
                                now_ms,
                            );
                            upsert_workflow_run(store, run)?;
                            eff.pushes.push(alert);
                            eff.hook_events.extend(events);
                            return Ok(AdvanceOutcome::Ready(eff));
                        }
                        let Some(entry) = cache.get_entry(target_id) else {
                            return Ok(AdvanceOutcome::NeedSessionInfo(vec![
                                target_id.to_string(),
                            ]));
                        };
                        let Some(target_sess) = entry.session.clone() else {
                            run.steps[idx].rendered_prompt = rendered;
                            let (alert, events) = fail_step_and_run_locked(
                                run,
                                idx,
                                ERR_MSG_MISSING_TARGET_SESSION,
                                now_ms,
                            );
                            upsert_workflow_run(store, run)?;
                            eff.pushes.push(alert);
                            eff.hook_events.extend(events);
                            return Ok(AdvanceOutcome::Ready(eff));
                        };
                        if target_sess.has_queued_prompts {
                            run.steps[idx].rendered_prompt = rendered;
                            let (alert, events) = fail_step_and_run_locked(
                                run,
                                idx,
                                "Target session has queued prompts",
                                now_ms,
                            );
                            upsert_workflow_run(store, run)?;
                            eff.pushes.push(alert);
                            eff.hook_events.extend(events);
                            return Ok(AdvanceOutcome::Ready(eff));
                        }
                        if target_sess.is_external_busy {
                            run.steps[idx].rendered_prompt = rendered;
                            let (alert, events) = fail_step_and_run_locked(
                                run,
                                idx,
                                "Target session is currently active in Antigravity IDE",
                                now_ms,
                            );
                            upsert_workflow_run(store, run)?;
                            eff.pushes.push(alert);
                            eff.hook_events.extend(events);
                            return Ok(AdvanceOutcome::Ready(eff));
                        }
                        match self.is_session_busy_for_target_locked(
                            guard,
                            store,
                            cache,
                            &target_sess.id,
                            &run.id,
                        ) {
                            BusyCheckOutcome::NeedSessionInfo(missing) => {
                                return Ok(AdvanceOutcome::NeedSessionInfo(missing));
                            }
                            BusyCheckOutcome::Busy => {
                                let label = first_non_empty(&[
                                    target_sess.title.trim(),
                                    target_sess.project_name.trim(),
                                    &target_sess.id,
                                ]);
                                let wait_note = format!("Waiting for session {label} to finish...");
                                park_wait_note = Some((target_sess.id, wait_note));
                                mode = DispatchMode::Continue;
                                target_session_id = String::new();
                            }
                            BusyCheckOutcome::Free => {
                                mode = DispatchMode::Continue;
                                target_session_id = target_sess.id;
                                if !target_sess.workspace_path.trim().is_empty() {
                                    dispatch_workspace = target_sess.workspace_path;
                                }
                            }
                        }
                    } else {
                        match resolve_agent_step_target_from_cache(cache, run, &step_snapshot) {
                            TargetResolveOutcome::NeedSessionInfo(missing) => {
                                return Ok(AdvanceOutcome::NeedSessionInfo(missing));
                            }
                            TargetResolveOutcome::Resolved {
                                mode: resolved_mode,
                                session_id: resolved_sid,
                            } => {
                                mode = resolved_mode;
                                target_session_id = resolved_sid;
                            }
                        }

                        if mode == DispatchMode::Continue {
                            let Some(entry) = cache.get_entry(&target_session_id) else {
                                return Ok(AdvanceOutcome::NeedSessionInfo(vec![
                                    target_session_id,
                                ]));
                            };
                            if let Some(ref target_sess) = entry.session {
                                if target_sess.is_external_busy {
                                    run.steps[idx].rendered_prompt = rendered;
                                    let (alert, events) = fail_step_and_run_locked(
                                        run,
                                        idx,
                                        "Target session is currently active in Antigravity IDE",
                                        now_ms,
                                    );
                                    upsert_workflow_run(store, run)?;
                                    eff.pushes.push(alert);
                                    eff.hook_events.extend(events);
                                    return Ok(AdvanceOutcome::Ready(eff));
                                }
                                if !target_sess.workspace_path.trim().is_empty()
                                    && prev_step_targeted_session(run, &target_sess.id)
                                {
                                    dispatch_workspace = target_sess.workspace_path.clone();
                                }
                            }
                            match self.is_session_busy_for_target_locked(
                                guard,
                                store,
                                cache,
                                &target_session_id,
                                &run.id,
                            ) {
                                BusyCheckOutcome::NeedSessionInfo(missing) => {
                                    return Ok(AdvanceOutcome::NeedSessionInfo(missing));
                                }
                                BusyCheckOutcome::Busy => {
                                    park_wait_note = Some((
                                        target_session_id.clone(),
                                        NOTE_WAITING_CURRENT_TURN.to_string(),
                                    ));
                                }
                                BusyCheckOutcome::Free => {}
                            }
                        }
                    }

                    if let Some((wait_sid, wait_note)) = park_wait_note {
                        run.steps[idx].rendered_prompt = rendered;
                        park_waiting_target_session_locked(
                            store, run, idx, &wait_sid, &wait_note, now_ms,
                        )?;
                        return Ok(AdvanceOutcome::Ready(eff));
                    }

                    let (parent_session_id, group_id, session_title) = match mode {
                        DispatchMode::Continue => (None, None, None),
                        DispatchMode::New | DispatchMode::NewSub => {
                            let parent = match resolve_new_session_parent_from_cache(
                                cache, run, idx, mode,
                            ) {
                                Ok(p) => p,
                                Err(missing) => {
                                    return Ok(AdvanceOutcome::NeedSessionInfo(missing));
                                }
                            };
                            let group = if parent.is_none() && !run.group_id.trim().is_empty() {
                                Some(run.group_id.trim().to_string())
                            } else {
                                None
                            };
                            let step_title = run.steps[idx].spec.title.clone();
                            let title = build_new_session_title(run, &step_title);
                            (parent, group, title)
                        }
                    };

                    // All cache lookups succeeded; commit state transition & dispatch registration.
                    run.waiting_target_session_id.clear();
                    if mode == DispatchMode::Continue
                        && ((step_snapshot.spec.session_mode
                            == Some(WorkflowSessionMode::Existing)
                            && step_snapshot.pending_retry_mode
                                != Some(WorkflowRetrySessionMode::New))
                            || run.steps[idx].note == NOTE_WAITING_CURRENT_TURN)
                    {
                        run.steps[idx].note.clear();
                    }
                    run.steps[idx].rendered_prompt = rendered.clone();

                    let step_model = {
                        let m = run.steps[idx].spec.model.trim();
                        (!m.is_empty()).then(|| m.to_string())
                    };
                    let step_hidden_context = {
                        let hc = run.steps[idx].spec.hidden_context.trim();
                        (!hc.is_empty()).then(|| hc.to_string())
                    };

                    {
                        let step = &mut run.steps[idx];
                        step.status = WorkflowStepStatus::Running;
                        step.attempts = step.attempts.saturating_add(1);
                        step.started_at_ms = Some(now_ms);
                        step.finished_at_ms = None;
                        step.error_message.clear();
                        step.pending_retry_note.clear();
                        step.pending_retry_mode = None;

                        if mode == DispatchMode::Continue {
                            guard.recent_sync_completed.remove(&target_session_id);
                            step.session_id = target_session_id.clone();
                            run.current_session_id = target_session_id.clone();
                            append_unique_string(&mut run.session_ids, &target_session_id);
                        } else {
                            step.session_id.clear();
                        }
                    }

                    run.pause_reason.clear();
                    run.error_message.clear();
                    run.updated_at_ms = now_ms;

                    guard.dispatch_seq = guard.dispatch_seq.saturating_add(1);
                    let seq = guard.dispatch_seq;
                    guard.in_flight_dispatch.insert(
                        run.id.clone(),
                        InFlightDispatch {
                            step_index: idx,
                            seq,
                            session_id: target_session_id.clone(),
                            is_feature_planning: run.is_feature_planning
                                || run.is_feature_spec_draft,
                            early_completed: false,
                            early_completed_output: None,
                            early_completed_raw_output: None,
                            early_stopped: false,
                            early_error: None,
                        },
                    );

                    if let Err(err) = upsert_workflow_run(store, run) {
                        guard.in_flight_dispatch.remove(&run.id);
                        return Err(err);
                    }

                    push_step_started_hook_events(
                        &mut eff,
                        run,
                        idx,
                        mode,
                        &target_session_id,
                        now_ms,
                    );

                    eff.job = Some(Box::new(DispatchJob {
                        run_id: run.id.clone(),
                        step_index: idx,
                        seq,
                        mode,
                        session_id: target_session_id,
                        is_feature_planning: run.is_feature_planning || run.is_feature_spec_draft,
                        agent_type: effective_agent,
                        model: step_model,
                        hidden_context: step_hidden_context,
                        session_title,
                        parent_session_id,
                        group_id,
                        workspace_path: dispatch_workspace,
                        prompt: rendered,
                        attachments: step_snapshot.spec.attachments.clone(),
                    }));
                    return Ok(AdvanceOutcome::Ready(eff));
                }
            }
        }
    }

    pub(crate) fn advance_after_event_locked_with_cache(
        &self,
        guard: &mut EngineState,
        store: &SettingsStore,
        cache: &RunnerSessionCache,
        task_cache: &mut TaskStatusCache,
        run: &mut WorkflowRun,
        now_ms: i64,
    ) -> AdvanceOutcome {
        match self.advance_run_locked_with_cache(guard, store, cache, task_cache, run, now_ms) {
            Ok(outcome) => outcome,
            Err(err) => {
                let mut eff = AdvanceEffects::default();
                if run.status == WorkflowRunStatus::Running {
                    let idx = valid_step_index(run).unwrap_or(0);
                    let (alert, events) =
                        fail_step_and_run_locked(run, idx, &err.to_string(), now_ms);
                    let _ = upsert_workflow_run(store, run);
                    eff.pushes.push(alert);
                    eff.hook_events.extend(events);
                }
                AdvanceOutcome::Ready(eff)
            }
        }
    }

    pub(crate) fn execute_effects(&self, eff: AdvanceEffects) {
        self.emit_hook_events(eff.hook_events);
        if let Some(job) = eff.job {
            self.launch_dispatch(*job);
        }
        if let Some(dag) = eff.dag {
            if let Some((run_id, step_index, now_ms)) = dag.eval_job {
                self.spawn_evaluate_worker(run_id, step_index, false, now_ms);
            }
            if let Some((run_id, step_index, now_ms)) = dag.script_job {
                self.spawn_run_script_worker(run_id, step_index, false, now_ms);
            }
            if let Some((run_id, now_ms)) = dag.dag_schedule {
                self.schedule_dag_after_effects(&run_id, now_ms);
            }
        }
        for alert in eff.pushes {
            self.send_push(alert);
        }
        // `execute_effects` always runs after `mu` is released; filesystem/DB
        // attachment cleanup must never happen under the engine mutex.
        if !eff.cleanup_run_ids.is_empty()
            && let Some(store) = self.inner.settings_store.as_ref()
        {
            for rid in &eff.cleanup_run_ids {
                let _ = crate::attachments::delete_unbound_workflow_attachments(
                    store,
                    rid,
                    &HashSet::new(),
                );
            }
        }
    }

    /// Rolls back a `start_run` persistence+binding commit when the initial
    /// advance fails: deletes the partial run row and releases upload bindings
    /// back to `Draft`. Call ONLY while holding `mu` (all ops are short txs).
    fn rollback_start_run_persistence(
        &self,
        store: &SettingsStore,
        run_id: &str,
        upload_ids: &[String],
        now_ms: i64,
    ) {
        let _ = crate::attachments::unbind_workflow_uploads(store, run_id, upload_ids);
        let _ = super::store::delete_workflow_run(&self.inner.paths, store, run_id, now_ms);
    }

    /// Removes workflow-owned uploads that are no longer referenced after a run
    /// reached a terminal state or was deleted. Call ONLY outside `mu`.
    pub(crate) fn cleanup_terminal_run_attachments(&self, run_id: &str) {
        let rid = run_id.trim();
        if rid.is_empty() {
            return;
        }
        if let Some(store) = self.inner.settings_store.as_ref() {
            let _ = crate::attachments::delete_unbound_workflow_attachments(
                store,
                rid,
                &HashSet::new(),
            );
        }
    }

    fn launch_dispatch(&self, job: DispatchJob) {
        let engine = self.clone();
        let mut guard = self.lock_mu();
        if guard.closed {
            if guard
                .in_flight_dispatch
                .get(&job.run_id)
                .is_some_and(|d| d.seq == job.seq)
            {
                guard.in_flight_dispatch.remove(&job.run_id);
            }
            return;
        }
        guard.workers.retain(|h| !h.is_finished());

        let run_id_for_fallback = job.run_id.clone();
        let seq_for_fallback = job.seq;
        match std::thread::Builder::new()
            .name("workflow-dispatch".to_string())
            .spawn(move || {
                engine.dispatch_agent_step(job);
            }) {
            Ok(handle) => {
                guard.workers.push(handle);
            }
            Err(err) => {
                if guard
                    .in_flight_dispatch
                    .get(&run_id_for_fallback)
                    .is_some_and(|d| d.seq == seq_for_fallback)
                {
                    guard.in_flight_dispatch.remove(&run_id_for_fallback);
                }
                if let Some(ref store) = self.inner.settings_store
                    && let Ok(Some(mut run)) =
                        get_workflow_run(&self.inner.paths, store, &run_id_for_fallback)
                    && let Some(idx) = valid_step_index(&run)
                {
                    let (alert, hook_events) = fail_step_and_run_locked(
                        &mut run,
                        idx,
                        &format!("Failed to spawn workflow dispatch worker: {err}"),
                        current_epoch_ms(),
                    );
                    let _ = upsert_workflow_run(store, &run);
                    self.rebuild_auto_approve_sessions_locked(store);
                    drop(guard);
                    self.notify_state_changed();
                    self.emit_hook_events(hook_events.to_vec());
                    self.send_push(alert);
                }
            }
        }
    }

    fn dispatch_agent_step(&self, job: DispatchJob) {
        let Some(ref runner) = self.inner.runner else {
            let err =
                WorkflowError::RunnerUnavailable("Workflow session runner unavailable".to_string());
            if job.mode == DispatchMode::Continue {
                self.finish_continue_dispatch(job, Err(err));
            } else {
                self.finish_new_session_dispatch(job, Err(err));
            }
            return;
        };

        if job.mode == DispatchMode::Continue {
            let res = runner.send_prompt(WorkflowSendPromptParams {
                workflow_run_id: job.run_id.clone(),
                session_id: job.session_id.clone(),
                workspace_path: job.workspace_path.clone(),
                prompt: job.prompt.clone(),
                attachments: job.attachments.clone(),
                model: job.model.clone(),
                hidden_context: job.hidden_context.clone(),
            });
            self.finish_continue_dispatch(job, res);
            return;
        }

        let res = runner.start_new_session(WorkflowStartSessionParams {
            workflow_run_id: job.run_id.clone(),
            agent_type: job.agent_type.clone(),
            workspace_path: job.workspace_path.clone(),
            prompt: job.prompt.clone(),
            attachments: job.attachments.clone(),
            model: job.model.clone(),
            hidden_context: job.hidden_context.clone(),
            session_title: job.session_title.clone(),
            parent_session_id: job.parent_session_id.clone(),
            group_id: job.group_id.clone(),
            worktree: None,
        });
        self.finish_new_session_dispatch(job, res);
    }

    fn finish_continue_dispatch(&self, job: DispatchJob, result: Result<(), WorkflowError>) {
        let Some(ref store) = self.inner.settings_store else {
            return;
        };
        let now_ms = current_epoch_ms();

        // Pre-fetch session ref + output OUTSIDE `self.inner.mu`.
        let mut cache = self.new_session_cache();
        let mut task_cache = TaskStatusCache::default();
        self.populate_cache_with_raw(
            &mut cache,
            std::slice::from_ref(&job.session_id),
            true,
            job.is_feature_planning,
        );

        enum PostContinueAction {
            None,
            NotifyOnly,
            NotifyAndPush(Vec<WorkflowPushAlert>, Vec<TaskHookEvent>),
            Advance {
                primary_eff: Option<Box<AdvanceEffects>>,
                primary_pending: Option<PendingAdvance>,
                wake_eff: Option<Box<AdvanceEffects>>,
                wake_need_retry: Option<Vec<String>>,
                wake_pending: Option<PendingAdvance>,
            },
        }

        let action = {
            let mut guard = self.lock_mu();
            if guard.closed {
                if guard
                    .in_flight_dispatch
                    .get(&job.run_id)
                    .is_some_and(|d| d.seq == job.seq)
                {
                    guard.in_flight_dispatch.remove(&job.run_id);
                }
                return;
            }
            let Some(in_flight) = guard.in_flight_dispatch.get(&job.run_id).cloned() else {
                return;
            };
            if in_flight.seq != job.seq || in_flight.step_index != job.step_index {
                return;
            }
            guard.in_flight_dispatch.remove(&job.run_id);

            let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, &job.run_id) else {
                return;
            };
            if job.step_index >= run.steps.len() {
                return;
            }

            if in_flight.early_stopped {
                if run.status == WorkflowRunStatus::Cancelled {
                    return;
                }
                run.steps[job.step_index].status = WorkflowStepStatus::Failed;
                run.steps[job.step_index].error_message = ERR_MSG_MANUAL_STOP.to_string();
                run.steps[job.step_index].finished_at_ms = Some(now_ms);
                run.status = WorkflowRunStatus::Paused;
                run.pause_reason = PAUSE_REASON_MANUAL_STOP.to_string();
                run.error_message.clear();
                run.updated_at_ms = now_ms;
                let _ = upsert_workflow_run(store, &run);
                let _ = self.pause_waiting_target_runs_locked(
                    store,
                    &job.session_id,
                    PAUSE_REASON_TURN_STOPPED,
                    now_ms,
                );
                self.rebuild_auto_approve_sessions_locked(store);
                PostContinueAction::NotifyOnly
            } else if result.is_err() || in_flight.early_error.is_some() {
                if run.status == WorkflowRunStatus::Cancelled {
                    return;
                }
                let err_msg = match result {
                    Err(err) => err.to_string(),
                    Ok(()) => in_flight
                        .early_error
                        .unwrap_or_else(|| ERR_MSG_SESSION_ERROR.to_string()),
                };
                let (alert, events) =
                    fail_step_and_run_locked(&mut run, job.step_index, &err_msg, now_ms);
                let _ = upsert_workflow_run(store, &run);
                let mut pushes = vec![alert];
                pushes.extend(self.pause_waiting_target_runs_locked(
                    store,
                    &job.session_id,
                    PAUSE_REASON_TURN_ERROR,
                    now_ms,
                ));
                self.rebuild_auto_approve_sessions_locked(store);
                PostContinueAction::NotifyAndPush(pushes, events.to_vec())
            } else if run.status != WorkflowRunStatus::Running
                || run.current_step_index != job.step_index as isize
            {
                if in_flight.early_completed
                    && run.status == WorkflowRunStatus::Paused
                    && run.current_step_index == job.step_index as isize
                    && run.steps[job.step_index].status == WorkflowStepStatus::Running
                {
                    let (output, hook_output) = resolve_step_completion_outputs(
                        &in_flight,
                        &cache,
                        &run,
                        &job.session_id,
                        None,
                    );
                    let completed_ev = complete_step_with_hook_output_locked(
                        &mut run,
                        job.step_index,
                        output,
                        hook_output,
                        now_ms,
                    );
                    let _ = upsert_workflow_run(store, &run);

                    let mut wake_eff = None;
                    let mut wake_need_retry = None;
                    let mut wake_pending = None;
                    match self.wake_waiting_target_run_locked_with_cache(
                        &mut guard,
                        store,
                        &cache,
                        &mut task_cache,
                        &job.session_id,
                        now_ms,
                    ) {
                        WakeOutcome::None => {}
                        WakeOutcome::Woke(eff) => wake_eff = Some(eff),
                        WakeOutcome::NeedSessionInfo(missing) => wake_need_retry = Some(missing),
                        WakeOutcome::NeedRunAdvance {
                            pending,
                            effects_so_far,
                            ..
                        } => {
                            wake_eff = Some(effects_so_far);
                            wake_pending = Some(pending);
                        }
                    }
                    self.rebuild_auto_approve_sessions_locked(store);
                    PostContinueAction::Advance {
                        primary_eff: Some(Box::new(AdvanceEffects {
                            hook_events: vec![completed_ev],
                            ..AdvanceEffects::default()
                        })),
                        primary_pending: None,
                        wake_eff: wake_eff.map(Box::new),
                        wake_need_retry,
                        wake_pending,
                    }
                } else {
                    PostContinueAction::None
                }
            } else {
                let sess_opt = cache.get_session(&job.session_id);
                if let Some(ref sess) = sess_opt
                    && sess.status == SessionStatus::Error
                {
                    let err_msg = first_non_empty(&[&sess.summary, ERR_MSG_SESSION_ERROR]);
                    let (alert, events) =
                        fail_step_and_run_locked(&mut run, job.step_index, &err_msg, now_ms);
                    let _ = upsert_workflow_run(store, &run);
                    let mut pushes = vec![alert];
                    pushes.extend(self.pause_waiting_target_runs_locked(
                        store,
                        &job.session_id,
                        PAUSE_REASON_TURN_ERROR,
                        now_ms,
                    ));
                    self.rebuild_auto_approve_sessions_locked(store);
                    PostContinueAction::NotifyAndPush(pushes, events.to_vec())
                } else {
                    let sync_completed = in_flight.early_completed
                        || sess_opt
                            .as_ref()
                            .is_some_and(|s| s.status == SessionStatus::Idle);
                    if sync_completed {
                        if !in_flight.early_completed {
                            record_recent_sync_completed_locked(&mut guard, &job.session_id);
                        }
                        let (output, hook_output) = resolve_step_completion_outputs(
                            &in_flight,
                            &cache,
                            &run,
                            &job.session_id,
                            sess_opt.as_ref(),
                        );
                        let completed_ev = complete_step_with_hook_output_locked(
                            &mut run,
                            job.step_index,
                            output,
                            hook_output,
                            now_ms,
                        );
                        let _ = upsert_workflow_run(store, &run);

                        let mut primary_eff = AdvanceEffects {
                            hook_events: vec![completed_ev],
                            ..AdvanceEffects::default()
                        };
                        let mut primary_pending = None;
                        let mut wake_eff = None;
                        let mut wake_need_retry = None;
                        let mut wake_pending = None;

                        match self.advance_after_event_locked_with_cache(
                            &mut guard,
                            store,
                            &cache,
                            &mut task_cache,
                            &mut run,
                            now_ms,
                        ) {
                            AdvanceOutcome::Ready(eff) => {
                                append_effects(&mut primary_eff, eff);
                                match self.wake_waiting_target_run_locked_with_cache(
                                    &mut guard,
                                    store,
                                    &cache,
                                    &mut task_cache,
                                    &job.session_id,
                                    now_ms,
                                ) {
                                    WakeOutcome::None => {}
                                    WakeOutcome::Woke(eff) => wake_eff = Some(eff),
                                    WakeOutcome::NeedSessionInfo(missing) => {
                                        wake_need_retry = Some(missing);
                                    }
                                    WakeOutcome::NeedRunAdvance {
                                        pending,
                                        effects_so_far,
                                        ..
                                    } => {
                                        wake_eff = Some(effects_so_far);
                                        wake_pending = Some(pending);
                                    }
                                }
                            }
                            other => {
                                let (_, pending) = split_advance_outcome(&run.id, other);
                                primary_pending = pending;
                                // Defer waking waiters until `run` finishes advancing its next step.
                                wake_need_retry = Some(Vec::new());
                            }
                        }

                        self.rebuild_auto_approve_sessions_locked(store);
                        PostContinueAction::Advance {
                            primary_eff: Some(Box::new(primary_eff)),
                            primary_pending,
                            wake_eff: wake_eff.map(Box::new),
                            wake_need_retry,
                            wake_pending,
                        }
                    } else {
                        PostContinueAction::None
                    }
                }
            }
        };

        match action {
            PostContinueAction::None => {}
            PostContinueAction::NotifyOnly => self.notify_state_changed(),
            PostContinueAction::NotifyAndPush(pushes, hook_events) => {
                self.notify_state_changed();
                self.emit_hook_events(hook_events);
                for alert in pushes {
                    self.send_push(alert);
                }
            }
            PostContinueAction::Advance {
                mut primary_eff,
                primary_pending,
                mut wake_eff,
                wake_need_retry,
                wake_pending,
            } => {
                if let Some(pending) = primary_pending {
                    if let Some(eff) = primary_eff.as_deref_mut()
                        && !eff.hook_events.is_empty()
                    {
                        self.emit_hook_events(std::mem::take(&mut eff.hook_events));
                    }
                    if let Some((_, extra)) =
                        self.resolve_pending_advance(pending, now_ms, &mut cache, &mut task_cache)
                    {
                        let eff =
                            primary_eff.get_or_insert_with(|| Box::new(AdvanceEffects::default()));
                        append_effects(eff, extra);
                    }
                }
                if let Some(missing) = wake_need_retry {
                    if !missing.is_empty() {
                        self.populate_cache(&mut cache, &missing, false);
                    }
                    let (woke_loop, loop_eff) =
                        self.wake_waiting_target_loop(&job.session_id, now_ms, &mut cache);
                    if woke_loop {
                        let eff =
                            wake_eff.get_or_insert_with(|| Box::new(AdvanceEffects::default()));
                        append_effects(eff, loop_eff);
                    }
                } else if let Some(pending) = wake_pending {
                    if let Some(eff) = wake_eff.as_deref_mut()
                        && !eff.hook_events.is_empty()
                    {
                        self.emit_hook_events(std::mem::take(&mut eff.hook_events));
                    }
                    if let Some((_, extra)) =
                        self.resolve_pending_advance(pending, now_ms, &mut cache, &mut task_cache)
                    {
                        let eff =
                            wake_eff.get_or_insert_with(|| Box::new(AdvanceEffects::default()));
                        append_effects(eff, extra);
                    }
                }

                self.notify_state_changed();
                if let Some(pe) = primary_eff {
                    self.execute_effects(*pe);
                }
                if let Some(we) = wake_eff {
                    self.execute_effects(*we);
                }
            }
        }
    }

    fn finish_new_session_dispatch(&self, job: DispatchJob, result: Result<String, WorkflowError>) {
        let Some(ref store) = self.inner.settings_store else {
            return;
        };
        let now_ms = current_epoch_ms();

        // Pre-fetch new session ref + output OUTSIDE `self.inner.mu`.
        let mut cache = self.new_session_cache();
        let mut task_cache = TaskStatusCache::default();
        if let Ok(ref raw_sid) = result {
            let trimmed = raw_sid.trim();
            if !trimmed.is_empty() {
                self.populate_cache_with_raw(
                    &mut cache,
                    &[trimmed.to_string()],
                    true,
                    job.is_feature_planning,
                );
            }
        }

        enum PostNewAction {
            NotifyOnly {
                sweep_auto_approve: bool,
                hook_events: Vec<TaskHookEvent>,
            },
            NotifyAndPush(Vec<WorkflowPushAlert>, Vec<TaskHookEvent>),
            Advance {
                eff: Option<AdvanceEffects>,
                pending_advance: Option<PendingAdvance>,
            },
        }

        let action = {
            let mut bound_new_sid = false;
            let mut linked_ev: Option<TaskHookEvent> = None;
            let mut guard = self.lock_mu();
            if guard.closed {
                if guard
                    .in_flight_dispatch
                    .get(&job.run_id)
                    .is_some_and(|d| d.seq == job.seq)
                {
                    guard.in_flight_dispatch.remove(&job.run_id);
                }
                return;
            }
            let Some(mut in_flight) = guard.in_flight_dispatch.get(&job.run_id).cloned() else {
                return;
            };
            if in_flight.seq != job.seq || in_flight.step_index != job.step_index {
                return;
            }
            guard.in_flight_dispatch.remove(&job.run_id);

            let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, &job.run_id) else {
                return;
            };
            if job.step_index >= run.steps.len() {
                return;
            }

            if let Ok(ref raw_sid) = result {
                let new_sid = raw_sid.trim().to_string();
                prune_early_unmatched_locked(&mut guard);
                if !new_sid.is_empty()
                    && let Some((_, ev)) = guard.early_unmatched_events.remove(&new_sid)
                {
                    match ev {
                        EarlySessionEvent::Completed { output, raw_output } => {
                            in_flight.early_completed = true;
                            in_flight.early_completed_output = Some(output);
                            in_flight.early_completed_raw_output = raw_output;
                        }
                        EarlySessionEvent::Stopped => in_flight.early_stopped = true,
                        EarlySessionEvent::Error(msg) => {
                            if in_flight.early_error.is_none() {
                                in_flight.early_error = Some(msg);
                            }
                        }
                    }
                }
                if !new_sid.is_empty() {
                    guard.recent_sync_completed.remove(&new_sid);
                    run.steps[job.step_index].session_id = new_sid.clone();
                    run.current_session_id = new_sid.clone();
                    append_unique_string(&mut run.session_ids, &new_sid);
                    run.updated_at_ms = now_ms;
                    let _ = upsert_workflow_run(store, &run);
                    self.rebuild_auto_approve_sessions_locked(store);
                    bound_new_sid = true;
                    if run.status != WorkflowRunStatus::Cancelled && !run.is_feature_spec_draft {
                        linked_ev = Some(TaskHookEvent::StepSessionLinked {
                            feature_id: run.feature_id.clone(),
                            task_id: effective_step_task_id(&run, job.step_index),
                            run_id: run.id.clone(),
                            is_planning: run.is_feature_planning,
                            session_id: new_sid,
                            now_ms,
                        });
                    }
                }
            }

            if in_flight.early_stopped {
                if run.status == WorkflowRunStatus::Cancelled {
                    return;
                }
                run.steps[job.step_index].status = WorkflowStepStatus::Failed;
                run.steps[job.step_index].error_message = ERR_MSG_MANUAL_STOP.to_string();
                run.steps[job.step_index].finished_at_ms = Some(now_ms);
                run.status = WorkflowRunStatus::Paused;
                run.pause_reason = PAUSE_REASON_MANUAL_STOP.to_string();
                run.error_message.clear();
                run.updated_at_ms = now_ms;
                let _ = upsert_workflow_run(store, &run);
                self.rebuild_auto_approve_sessions_locked(store);
                PostNewAction::NotifyOnly {
                    sweep_auto_approve: false,
                    hook_events: linked_ev.into_iter().collect(),
                }
            } else if result.is_err() || in_flight.early_error.is_some() {
                if run.status == WorkflowRunStatus::Cancelled {
                    return;
                }
                let err_msg = match result {
                    Err(err) => err.to_string(),
                    Ok(_) => in_flight
                        .early_error
                        .unwrap_or_else(|| ERR_MSG_SESSION_ERROR.to_string()),
                };
                let (alert, events) =
                    fail_step_and_run_locked(&mut run, job.step_index, &err_msg, now_ms);
                let _ = upsert_workflow_run(store, &run);
                self.rebuild_auto_approve_sessions_locked(store);
                let mut hook_events: Vec<TaskHookEvent> = linked_ev.into_iter().collect();
                hook_events.extend(events);
                PostNewAction::NotifyAndPush(vec![alert], hook_events)
            } else {
                let new_sid = match result {
                    Ok(raw) => raw.trim().to_string(),
                    Err(_) => String::new(),
                };
                if run.status != WorkflowRunStatus::Running
                    || run.current_step_index != job.step_index as isize
                {
                    let mut hook_events: Vec<TaskHookEvent> = linked_ev.into_iter().collect();
                    if in_flight.early_completed
                        && run.status == WorkflowRunStatus::Paused
                        && run.current_step_index == job.step_index as isize
                        && run.steps[job.step_index].status == WorkflowStepStatus::Running
                    {
                        let (output, hook_output) = resolve_step_completion_outputs(
                            &in_flight, &cache, &run, &new_sid, None,
                        );
                        let completed_ev = complete_step_with_hook_output_locked(
                            &mut run,
                            job.step_index,
                            output,
                            hook_output,
                            now_ms,
                        );
                        hook_events.push(completed_ev);
                        let _ = upsert_workflow_run(store, &run);
                    } else {
                        run.updated_at_ms = now_ms;
                        let _ = upsert_workflow_run(store, &run);
                    }
                    self.rebuild_auto_approve_sessions_locked(store);
                    PostNewAction::NotifyOnly {
                        sweep_auto_approve: false,
                        hook_events,
                    }
                } else {
                    let sess_opt = cache.get_session(&new_sid);
                    if let Some(ref sess) = sess_opt
                        && sess.status == SessionStatus::Error
                    {
                        let err_msg = first_non_empty(&[&sess.summary, ERR_MSG_SESSION_ERROR]);
                        let (alert, events) =
                            fail_step_and_run_locked(&mut run, job.step_index, &err_msg, now_ms);
                        let _ = upsert_workflow_run(store, &run);
                        self.rebuild_auto_approve_sessions_locked(store);
                        let mut hook_events: Vec<TaskHookEvent> = linked_ev.into_iter().collect();
                        hook_events.extend(events);
                        PostNewAction::NotifyAndPush(vec![alert], hook_events)
                    } else {
                        let sync_completed = in_flight.early_completed
                            || sess_opt
                                .as_ref()
                                .is_some_and(|s| s.status == SessionStatus::Idle);
                        if sync_completed {
                            if !in_flight.early_completed && !new_sid.is_empty() {
                                record_recent_sync_completed_locked(&mut guard, &new_sid);
                            }
                            let (output, hook_output) = resolve_step_completion_outputs(
                                &in_flight,
                                &cache,
                                &run,
                                &new_sid,
                                sess_opt.as_ref(),
                            );
                            let completed_ev = complete_step_with_hook_output_locked(
                                &mut run,
                                job.step_index,
                                output,
                                hook_output,
                                now_ms,
                            );
                            let _ = upsert_workflow_run(store, &run);
                            let mut combined = AdvanceEffects::default();
                            if let Some(ev) = linked_ev {
                                combined.hook_events.push(ev);
                            }
                            combined.hook_events.push(completed_ev);
                            let outcome = self.advance_after_event_locked_with_cache(
                                &mut guard,
                                store,
                                &cache,
                                &mut task_cache,
                                &mut run,
                                now_ms,
                            );
                            let (eff, pending) = split_advance_outcome(&run.id, outcome);
                            if let Some(e) = eff {
                                append_effects(&mut combined, e);
                            }
                            self.rebuild_auto_approve_sessions_locked(store);
                            PostNewAction::Advance {
                                eff: Some(combined),
                                pending_advance: pending,
                            }
                        } else {
                            run.updated_at_ms = now_ms;
                            let _ = upsert_workflow_run(store, &run);
                            self.rebuild_auto_approve_sessions_locked(store);
                            PostNewAction::NotifyOnly {
                                sweep_auto_approve: bound_new_sid
                                    && run.status.is_active()
                                    && run.auto_approve,
                                hook_events: linked_ev.into_iter().collect(),
                            }
                        }
                    }
                }
            }
        };

        match action {
            PostNewAction::NotifyOnly {
                sweep_auto_approve,
                hook_events,
            } => {
                self.notify_state_changed();
                self.emit_hook_events(hook_events);
                if sweep_auto_approve {
                    self.sweep_auto_approve();
                }
            }
            PostNewAction::NotifyAndPush(pushes, hook_events) => {
                self.notify_state_changed();
                self.emit_hook_events(hook_events);
                for alert in pushes {
                    self.send_push(alert);
                }
            }
            PostNewAction::Advance {
                mut eff,
                pending_advance,
            } => {
                if let Some(pending) = pending_advance {
                    if let Some(e) = eff.as_mut()
                        && !e.hook_events.is_empty()
                    {
                        self.emit_hook_events(std::mem::take(&mut e.hook_events));
                    }
                    if let Some((_, extra)) =
                        self.resolve_pending_advance(pending, now_ms, &mut cache, &mut task_cache)
                    {
                        let target = eff.get_or_insert_with(AdvanceEffects::default);
                        append_effects(target, extra);
                    }
                }
                self.notify_state_changed();
                if let Some(e) = eff {
                    self.execute_effects(e);
                }
            }
        }
    }

    pub(crate) fn is_session_busy_for_target_locked(
        &self,
        guard: &EngineState,
        store: &SettingsStore,
        cache: &RunnerSessionCache,
        target_session_id: &str,
        exclude_run_id: &str,
    ) -> BusyCheckOutcome {
        let sid = target_session_id.trim();
        if sid.is_empty() {
            return BusyCheckOutcome::Free;
        }
        if cache.has_runner {
            let Some(entry) = cache.get_entry(sid) else {
                return BusyCheckOutcome::NeedSessionInfo(vec![sid.to_string()]);
            };
            if entry.is_busy || entry.session.as_ref().is_some_and(|s| s.is_local_busy) {
                return BusyCheckOutcome::Busy;
            }
        }
        for (run_id, ds) in &guard.in_flight_dispatch {
            if run_id != exclude_run_id && ds.session_id.trim() == sid {
                return BusyCheckOutcome::Busy;
            }
        }
        let Ok(runs) = list_workflow_runs(&self.inner.paths, store) else {
            return BusyCheckOutcome::Free;
        };
        for r in runs {
            if r.id == exclude_run_id || r.status != WorkflowRunStatus::Running {
                continue;
            }
            if r.waiting_current_turn && r.current_session_id.trim() == sid {
                return BusyCheckOutcome::Busy;
            }
            if !r.waiting_current_turn
                && r.waiting_target_session_id.trim().is_empty()
                && let Some(idx) = valid_step_index(&r)
            {
                let st = &r.steps[idx];
                if st.spec.kind == WorkflowStepKind::AgentPrompt
                    && st.status == WorkflowStepStatus::Running
                    && st.session_id.trim() == sid
                {
                    return BusyCheckOutcome::Busy;
                }
            }
        }
        BusyCheckOutcome::Free
    }

    pub(crate) fn wake_waiting_target_run_locked_with_cache(
        &self,
        guard: &mut EngineState,
        store: &SettingsStore,
        cache: &RunnerSessionCache,
        task_cache: &mut TaskStatusCache,
        session_id: &str,
        now_ms: i64,
    ) -> WakeOutcome {
        let sid = session_id.trim();
        if sid.is_empty() {
            return WakeOutcome::None;
        }
        match self.is_session_busy_for_target_locked(guard, store, cache, sid, "") {
            BusyCheckOutcome::NeedSessionInfo(missing) => {
                return WakeOutcome::NeedSessionInfo(missing);
            }
            BusyCheckOutcome::Busy => return WakeOutcome::None,
            BusyCheckOutcome::Free => {}
        }
        let Ok(runs) = list_workflow_runs(&self.inner.paths, store) else {
            return WakeOutcome::None;
        };
        let mut waiters: Vec<WorkflowRun> = runs
            .into_iter()
            .filter(|r| {
                r.status == WorkflowRunStatus::Running && r.waiting_target_session_id.trim() == sid
            })
            .collect();
        if waiters.is_empty() {
            return WakeOutcome::None;
        }
        waiters.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut next_run = waiters.remove(0);
        let missing =
            collect_missing_with_ancestors(cache, &collect_run_session_ids(&next_run), false);
        if !missing.is_empty() {
            return WakeOutcome::NeedSessionInfo(missing);
        }

        next_run.waiting_target_session_id.clear();
        if let Some(idx) = valid_step_index(&next_run)
            && next_run.steps[idx].status == WorkflowStepStatus::Waiting
        {
            next_run.steps[idx].status = WorkflowStepStatus::Pending;
            next_run.steps[idx].note.clear();
        }
        next_run.updated_at_ms = now_ms;
        let _ = upsert_workflow_run(store, &next_run);
        let outcome = self.advance_after_event_locked_with_cache(
            guard,
            store,
            cache,
            task_cache,
            &mut next_run,
            now_ms,
        );
        match split_advance_outcome(&next_run.id, outcome) {
            (Some(eff), None) => WakeOutcome::Woke(eff),
            (_, Some(pending)) => WakeOutcome::NeedRunAdvance {
                run_id: next_run.id,
                pending,
                effects_so_far: AdvanceEffects::default(),
            },
            (None, None) => WakeOutcome::None,
        }
    }

    pub(crate) fn pause_waiting_target_runs_locked(
        &self,
        store: &SettingsStore,
        session_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Vec<WorkflowPushAlert> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Vec::new();
        }
        let Ok(runs) = list_workflow_runs(&self.inner.paths, store) else {
            return Vec::new();
        };
        let mut pushes = Vec::new();
        for mut r in runs {
            if r.status == WorkflowRunStatus::Running && r.waiting_target_session_id.trim() == sid {
                r.status = WorkflowRunStatus::Paused;
                r.pause_reason = reason.to_string();
                r.updated_at_ms = now_ms;
                if upsert_workflow_run(store, &r).is_ok() {
                    pushes.push(build_pause_push_alert(&r));
                }
            }
        }
        pushes
    }

    fn find_running_run_by_session_locked(
        &self,
        guard: &EngineState,
        store: &SettingsStore,
        session_id: &str,
    ) -> Option<WorkflowRun> {
        let runs = list_workflow_runs(&self.inner.paths, store).ok()?;
        runs.into_iter().find(|run| {
            run.status == WorkflowRunStatus::Running
                && run_actively_listens_to_session_locked(guard, run, session_id)
        })
    }

    fn find_paused_run_with_running_step_locked(
        &self,
        store: &SettingsStore,
        session_id: &str,
    ) -> Option<WorkflowRun> {
        let runs = list_workflow_runs(&self.inner.paths, store).ok()?;
        runs.into_iter().find(|run| {
            if run.status != WorkflowRunStatus::Paused {
                return false;
            }
            if run.waiting_current_turn && run.current_session_id.trim() == session_id {
                return true;
            }
            !run.waiting_current_turn
                && run.waiting_target_session_id.trim().is_empty()
                && valid_step_index(run).is_some_and(|idx| {
                    let active = &run.steps[idx];
                    active.status == WorkflowStepStatus::Running
                        && active.session_id.trim() == session_id
                })
        })
    }

    fn find_active_run_for_stop_locked(
        &self,
        guard: &EngineState,
        store: &SettingsStore,
        session_id: &str,
    ) -> Option<WorkflowRun> {
        let runs = list_workflow_runs(&self.inner.paths, store).ok()?;
        runs.into_iter().find(|run| {
            if run.status == WorkflowRunStatus::Running {
                return run_actively_listens_to_session_locked(guard, run, session_id);
            }
            if run.status == WorkflowRunStatus::Paused {
                if guard
                    .in_flight_dispatch
                    .get(&run.id)
                    .is_some_and(|d| d.session_id.trim() == session_id)
                {
                    return true;
                }
                return !run.waiting_current_turn
                    && run.waiting_target_session_id.trim().is_empty()
                    && valid_step_index(run).is_some_and(|idx| {
                        let active = &run.steps[idx];
                        active.status == WorkflowStepStatus::Running
                            && active.session_id.trim() == session_id
                    });
            }
            false
        })
    }

    fn dag_merge_lock(&self, run_id: &str) -> Arc<Mutex<()>> {
        let mut guard = self.lock_mu();
        Arc::clone(
            guard
                .dag_merge_locks
                .entry(run_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    fn schedule_dag_after_effects(&self, run_id: &str, now_ms: i64) {
        self.merge_approved_checkpoint_branches(run_id, now_ms);
        self.advance_dag_run_loop(run_id, now_ms);
    }

    fn merge_approved_checkpoint_branches(&self, run_id: &str, now_ms: i64) {
        let Some(ref store) = self.inner.settings_store else {
            return;
        };
        let to_merge: Vec<(usize, String, String, String)> = {
            let _guard = self.lock_mu();
            let Ok(Some(run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                return;
            };
            if !is_dag_run(&run) || has_active_conflict_resolve(&run) {
                return;
            }
            run.steps
                .iter()
                .enumerate()
                .filter_map(|(idx, step)| {
                    if step.spec.worktree_isolated
                        && step.status == WorkflowStepStatus::Completed
                        && !step.merged_into_feature
                        && !step.worktree_branch.trim().is_empty()
                        && (!has_pending_checkpoint_gate(&run.steps, idx)
                            || checkpoint_gate_approved(&run.steps, idx))
                    {
                        Some((
                            idx,
                            run.workspace_path.clone(),
                            step.worktree_path.clone(),
                            step.worktree_branch.clone(),
                        ))
                    } else {
                        None
                    }
                })
                .collect()
        };

        for (step_idx, workspace_path, wt_path, wt_branch) in to_merge {
            match self.merge_and_cleanup_step_worktree(
                run_id,
                step_idx,
                &workspace_path,
                &wt_path,
                &wt_branch,
                now_ms,
            ) {
                Ok(true) => {}
                Ok(false) => {
                    // Conflict encountered; stop merging subsequent branches until resolved/reviewed.
                    return;
                }
                Err(err) => {
                    self.handle_dag_step_failure(
                        run_id,
                        step_idx,
                        classify_failure_reason(&err),
                        &err,
                        now_ms,
                    );
                    return;
                }
            }
        }
    }

    /// Merges a completed step branch into the integration worktree.
    /// Returns `Ok(true)` when merged cleanly, `Ok(false)` when a conflict was handed off to the
    /// supervisor (or deferred because another conflict-resolve step is active), or `Err` on git error.
    fn merge_and_cleanup_step_worktree(
        &self,
        run_id: &str,
        step_idx: usize,
        _workspace_path: &str,
        _wt_path: &str,
        _wt_branch: &str,
        now_ms: i64,
    ) -> Result<bool, String> {
        let Some(ref store) = self.inner.settings_store else {
            return Ok(true);
        };
        // Strict lock order: ALWAYS acquire `merge_lock` before `mu`, never `mu` before `merge_lock`.
        let merge_lock = self.dag_merge_lock(run_id);
        let merge_guard = merge_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let (workspace_path, wt_path, wt_branch) = {
            let _guard = self.lock_mu();
            let Ok(Some(run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                return Ok(true);
            };
            let Some(step) = run.steps.get(step_idx) else {
                return Ok(true);
            };
            if step.merged_into_feature || step.worktree_branch.trim().is_empty() {
                return Ok(true);
            }
            if has_active_conflict_resolve(&run) {
                return Ok(false);
            }
            (
                run.workspace_path.clone(),
                step.worktree_path.clone(),
                step.worktree_branch.clone(),
            )
        };

        let integration_path =
            integration_worktree_path(&workspace_path, run_id).map_err(|err| err.to_string())?;
        // Hold `merge_guard` continuously across `merge` AND `abort_merge` (or until `merged_into_feature`
        // is persisted under `mu`) so no sibling thread can double-merge or see a conflicted index.
        let outcome = merge_step_into_integration(&integration_path, &wt_branch)
            .map_err(|err| err.to_string())?;
        if matches!(outcome, MergeOutcome::Conflict(_)) {
            let _ = abort_merge(&integration_path);
        }

        match outcome {
            MergeOutcome::Merged => {
                {
                    let _guard = self.lock_mu();
                    if let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id)
                        && let Some(step) = run.steps.get_mut(step_idx)
                    {
                        step.merged_into_feature = true;
                        step.worktree_path.clear();
                        step.worktree_branch.clear();
                        run.updated_at_ms = now_ms;
                        let _ = upsert_workflow_run(store, &run);
                    }
                }
                drop(merge_guard);
                if !wt_path.trim().is_empty() {
                    let handle = WorktreeHandle {
                        path: PathBuf::from(wt_path),
                        branch: wt_branch,
                    };
                    let _ = remove_worktree_and_branch(Path::new(&workspace_path), &handle, true);
                }
                Ok(true)
            }
            MergeOutcome::Conflict(summary) => {
                drop(merge_guard);
                self.handle_dag_merge_conflict(run_id, step_idx, summary, now_ms);
                Ok(false)
            }
        }
    }

    fn handle_dag_merge_conflict(
        &self,
        run_id: &str,
        step_idx: usize,
        summary: crate::worktree::ConflictSummary,
        now_ms: i64,
    ) {
        let detail = format!("Merge conflict in files: {}", summary.files.join(", "));
        let Some(ref store) = self.inner.settings_store else {
            return;
        };
        // Strict lock order: acquire `merge_lock` before `mu` so pushing `CONFLICT_RESOLVE_MARKER`
        // cannot race with an in-progress merge check.
        let merge_lock = self.dag_merge_lock(run_id);
        let merge_guard = merge_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let pause_action = {
            let guard = self.lock_mu();
            let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                return;
            };
            let Some(step) = run.steps.get(step_idx) else {
                return;
            };
            if has_active_conflict_resolve(&run) {
                return;
            }
            let ctx = FailureContext {
                step_id: step.spec.id.clone(),
                reason: FailureReason::MergeConflict(summary),
                attempts_used: step.attempts.saturating_sub(1),
                fix_steps_used: run.fix_steps_used,
                current_agent: step
                    .spec
                    .agent_type
                    .clone()
                    .or_else(|| Some(run.default_agent.clone())),
                tried_agents: guard
                    .dag_tried_agents
                    .get(&(run_id.to_string(), step_idx))
                    .cloned()
                    .unwrap_or_default(),
                step_fallbacks: step.spec.fallback_agents.clone(),
            };
            let decision = decide_supervisor_action(&run.execution_policy, &ctx);
            let can_inject_resolver = self.inner.runner.is_some()
                && !run.steps[step_idx].worktree_branch.trim().is_empty();
            let (event_kind, event_msg, inject_files) = match decision {
                SupervisorDecision::AutoResolveConflict { files } if can_inject_resolver => (
                    SupervisorEventKind::AutoResolveConflict,
                    format!(
                        "Attempting auto-resolve for conflict in {}",
                        files.join(", ")
                    ),
                    Some(files),
                ),
                SupervisorDecision::AutoResolveConflict { .. } => (
                    SupervisorEventKind::PauseForUser,
                    format!(
                        "Cannot auto-resolve conflict for step '{}' without an active runner and step branch; pausing for user",
                        ctx.step_id
                    ),
                    None,
                ),
                SupervisorDecision::PauseForUser { reason } => {
                    (SupervisorEventKind::PauseForUser, reason, None)
                }
                other => (
                    SupervisorEventKind::PauseForUser,
                    format!("{other:?}"),
                    None,
                ),
            };
            record_supervisor_event(&mut run, &ctx.step_id, event_kind, &event_msg, now_ms);
            if let Some(files) = inject_files {
                let target_id = run.steps[step_idx].spec.id.clone();
                let wt_branch = run.steps[step_idx].worktree_branch.clone();
                let fix_id = super::models::next_step_id(now_ms);
                let files_label = files.join(", ");
                let resolve_spec = WorkflowStepSpec {
                    id: fix_id,
                    title: format!("Auto-resolve conflict: {target_id}"),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: format!(
                        "Merge branch '{wt_branch}' into the current integration worktree (`git merge --no-ff --no-edit {wt_branch}`), resolve conflicts in [{files_label}], verify the result, and commit the merge."
                    ),
                    session_mode: Some(WorkflowSessionMode::New),
                    hidden_context: format!("{CONFLICT_RESOLVE_MARKER}{target_id}"),
                    worktree_isolated: false,
                    injected_by_supervisor: true,
                    ..Default::default()
                };
                run.steps.push(WorkflowStepRun {
                    spec: resolve_spec,
                    status: WorkflowStepStatus::Pending,
                    ..Default::default()
                });
                run.updated_at_ms = now_ms;
                let _ = upsert_workflow_run(store, &run);
                drop(guard);
                drop(merge_guard);
                self.notify_state_changed();
                self.advance_dag_run_loop(run_id, now_ms);
                return;
            }
            let action = self.apply_dag_pause_for_user_locked(
                store, &mut run, step_idx, &detail, &event_msg, now_ms,
            );
            drop(guard);
            drop(merge_guard);
            action
        };

        self.execute_dag_failure_action(run_id, pause_action, now_ms);
    }

    fn advance_dag_run_loop(&self, run_id: &str, now_ms: i64) {
        let Some(ref store) = self.inner.settings_store else {
            return;
        };
        let max_iters = 64usize;
        for _ in 0..max_iters {
            enum DagTick {
                Done,
                RunTaskStatus {
                    step_idx: usize,
                    feature_id: String,
                    task_id: String,
                    target_status: String,
                },
                Launch(
                    Vec<DagStepLaunch>,
                    Vec<TaskHookEvent>,
                    Vec<WorkflowPushAlert>,
                    bool,
                ),
            }

            let tick = {
                let mut guard = self.lock_mu();
                if guard.closed {
                    return;
                }
                let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                    return;
                };
                if run.status != WorkflowRunStatus::Running {
                    return;
                }

                let mut ready: Vec<usize> = ready_step_indices(&run.steps, false)
                    .into_iter()
                    .filter(|&idx| !has_unmerged_isolated_ancestor(&run.steps, idx))
                    .collect();
                for gate_idx in checkpoint_gate_ready_indices(&run.steps) {
                    if !ready.contains(&gate_idx) {
                        ready.push(gate_idx);
                    }
                }
                ready.sort_unstable();

                if let Some(&ts_idx) = ready
                    .iter()
                    .find(|&&i| run.steps[i].spec.kind == WorkflowStepKind::UpdateTaskStatus)
                {
                    DagTick::RunTaskStatus {
                        step_idx: ts_idx,
                        feature_id: run.feature_id.clone(),
                        task_id: effective_step_task_id(&run, ts_idx),
                        target_status: run.steps[ts_idx].spec.target_status.clone(),
                    }
                } else if let Some(&cp_idx) = ready
                    .iter()
                    .find(|&&i| run.steps[i].spec.kind == WorkflowStepKind::Checkpoint)
                {
                    let step = &mut run.steps[cp_idx];
                    step.status = WorkflowStepStatus::Waiting;
                    if step.started_at_ms.is_none() {
                        step.started_at_ms = Some(now_ms);
                    }
                    step.finished_at_ms = None;
                    step.error_message.clear();
                    run.status = WorkflowRunStatus::WaitingCheckpoint;
                    run.current_step_index = isize::try_from(cp_idx).unwrap_or(0);
                    run.pause_reason.clear();
                    run.updated_at_ms = now_ms;
                    let _ = upsert_workflow_run(store, &run);
                    let alert = build_checkpoint_push_alert(&run, cp_idx);
                    DagTick::Launch(Vec::new(), Vec::new(), vec![alert], true)
                } else {
                    let max_concurrency = run.execution_policy.normalized().max_concurrency;
                    let mut running_slots = run
                        .steps
                        .iter()
                        .filter(|s| {
                            s.status == WorkflowStepStatus::Running
                                && matches!(
                                    s.spec.kind,
                                    WorkflowStepKind::AgentPrompt
                                        | WorkflowStepKind::EvaluateResult
                                        | WorkflowStepKind::RunScript
                                )
                        })
                        .count();

                    let mut launches = Vec::new();
                    let mut hook_events = Vec::new();
                    let mut changed = false;

                    for idx in ready {
                        if running_slots >= max_concurrency {
                            break;
                        }
                        match run.steps[idx].spec.kind {
                            WorkflowStepKind::AgentPrompt => {
                                let retry_note = run.steps[idx].pending_retry_note.clone();
                                let rendered = render_step_prompt(&run, idx, &retry_note);
                                let step_spec = run.steps[idx].spec.clone();
                                let effective_agent = step_spec
                                    .agent_type
                                    .clone()
                                    .unwrap_or_else(|| run.default_agent.clone());
                                let step_model = {
                                    let m = step_spec.model.trim();
                                    (!m.is_empty()).then(|| m.to_string())
                                };
                                let step_hidden_context = {
                                    let hc = step_spec.hidden_context.trim();
                                    (!hc.is_empty()).then(|| hc.to_string())
                                };
                                let session_title = build_new_session_title(&run, &step_spec.title);
                                let worktree_isolated = step_spec.worktree_isolated;
                                let existing_wt_path = run.steps[idx].worktree_path.clone();
                                let existing_wt_branch = run.steps[idx].worktree_branch.clone();
                                let use_integration_cwd = step_spec.injected_by_supervisor
                                    && !run.feature_branch.trim().is_empty();

                                // Force New session mode for worktree-isolated steps (DAG steps always launch fresh sessions).

                                let step = &mut run.steps[idx];
                                step.rendered_prompt = rendered.clone();
                                step.status = WorkflowStepStatus::Running;
                                step.attempts = step.attempts.saturating_add(1);
                                step.started_at_ms = Some(now_ms);
                                step.finished_at_ms = None;
                                step.error_message.clear();
                                step.pending_retry_note.clear();
                                step.pending_retry_mode = None;
                                step.session_id.clear();

                                run.current_step_index = isize::try_from(idx).unwrap_or(0);
                                run.pause_reason.clear();
                                run.error_message.clear();
                                run.updated_at_ms = now_ms;

                                guard.dispatch_seq = guard.dispatch_seq.saturating_add(1);
                                let seq = guard.dispatch_seq;
                                guard.dag_in_flight.insert(
                                    (run.id.clone(), idx),
                                    InFlightDispatch {
                                        step_index: idx,
                                        seq,
                                        session_id: String::new(),
                                        is_feature_planning: false,
                                        early_completed: false,
                                        early_completed_output: None,
                                        early_completed_raw_output: None,
                                        early_stopped: false,
                                        early_error: None,
                                    },
                                );
                                if !run.is_feature_spec_draft {
                                    hook_events.push(TaskHookEvent::StepStarted {
                                        feature_id: run.feature_id.clone(),
                                        task_id: effective_step_task_id(&run, idx),
                                        run_id: run.id.clone(),
                                        now_ms,
                                    });
                                }

                                launches.push(DagStepLaunch::Agent(Box::new(DagAgentJob {
                                    run_id: run.id.clone(),
                                    step_index: idx,
                                    step_id: step_spec.id.clone(),
                                    seq,
                                    agent_type: effective_agent,
                                    model: step_model,
                                    hidden_context: step_hidden_context,
                                    session_title,
                                    group_id: (!run.group_id.trim().is_empty())
                                        .then(|| run.group_id.trim().to_string()),
                                    repo_root: run.workspace_path.clone(),
                                    feature_branch: run.feature_branch.clone(),
                                    worktree_isolated,
                                    use_integration_cwd,
                                    existing_wt_path,
                                    existing_wt_branch,
                                    prompt: rendered,
                                    attachments: step_spec.attachments,
                                })));
                                running_slots = running_slots.saturating_add(1);
                                changed = true;
                            }
                            WorkflowStepKind::EvaluateResult => {
                                let step = &mut run.steps[idx];
                                step.status = WorkflowStepStatus::Running;
                                step.attempts = step.attempts.saturating_add(1);
                                step.started_at_ms = Some(now_ms);
                                step.finished_at_ms = None;
                                step.error_message.clear();
                                run.current_step_index = isize::try_from(idx).unwrap_or(0);
                                run.updated_at_ms = now_ms;
                                launches.push(DagStepLaunch::Evaluate {
                                    run_id: run.id.clone(),
                                    step_index: idx,
                                    now_ms,
                                });
                                running_slots = running_slots.saturating_add(1);
                                changed = true;
                            }
                            WorkflowStepKind::RunScript => {
                                let step = &mut run.steps[idx];
                                step.status = WorkflowStepStatus::Running;
                                step.attempts = step.attempts.saturating_add(1);
                                step.started_at_ms = Some(now_ms);
                                step.finished_at_ms = None;
                                step.error_message.clear();
                                run.current_step_index = isize::try_from(idx).unwrap_or(0);
                                run.updated_at_ms = now_ms;
                                launches.push(DagStepLaunch::RunScript {
                                    run_id: run.id.clone(),
                                    step_index: idx,
                                    now_ms,
                                });
                                running_slots = running_slots.saturating_add(1);
                                changed = true;
                            }
                            WorkflowStepKind::UpdateTaskStatus | WorkflowStepKind::Checkpoint => {}
                        }
                    }

                    if changed {
                        let _ = upsert_workflow_run(store, &run);
                        self.rebuild_auto_approve_sessions_locked(store);
                        DagTick::Launch(launches, hook_events, Vec::new(), true)
                    } else {
                        let has_running = run
                            .steps
                            .iter()
                            .any(|s| s.status == WorkflowStepStatus::Running);
                        let has_finalizing = guard.dag_finalizing.iter().any(|(r, _)| r == &run.id);
                        if has_running || has_finalizing {
                            DagTick::Done
                        } else if let Some(wait_idx) = run
                            .steps
                            .iter()
                            .position(|s| s.status == WorkflowStepStatus::Waiting)
                        {
                            run.status = WorkflowRunStatus::WaitingCheckpoint;
                            run.current_step_index = isize::try_from(wait_idx).unwrap_or(0);
                            run.updated_at_ms = now_ms;
                            let _ = upsert_workflow_run(store, &run);
                            self.rebuild_auto_approve_sessions_locked(store);
                            DagTick::Launch(Vec::new(), Vec::new(), Vec::new(), true)
                        } else if run
                            .steps
                            .iter()
                            .any(|s| s.status == WorkflowStepStatus::Failed)
                        {
                            let reason = run
                                .steps
                                .iter()
                                .find(|s| s.status == WorkflowStepStatus::Failed)
                                .map(|s| {
                                    first_non_empty(&[
                                        &s.error_message,
                                        "One or more DAG branches failed",
                                    ])
                                })
                                .unwrap_or_else(|| "One or more DAG branches failed".to_string());
                            run.status = WorkflowRunStatus::Paused;
                            run.pause_reason = reason;
                            run.updated_at_ms = now_ms;
                            let _ = upsert_workflow_run(store, &run);
                            self.rebuild_auto_approve_sessions_locked(store);
                            let alert = build_pause_push_alert(&run);
                            DagTick::Launch(Vec::new(), Vec::new(), vec![alert], true)
                        } else if run.steps.iter().all(|s| {
                            matches!(
                                s.status,
                                WorkflowStepStatus::Completed | WorkflowStepStatus::Skipped
                            )
                        }) {
                            run.status = WorkflowRunStatus::Completed;
                            run.pause_reason.clear();
                            run.error_message.clear();
                            run.updated_at_ms = now_ms;
                            run.finished_at_ms = Some(now_ms);
                            let _ = upsert_workflow_run(store, &run);
                            guard.dag_merge_locks.remove(&run.id);
                            guard.dag_tried_agents.retain(|(r, _), _| r != &run.id);
                            self.rebuild_auto_approve_sessions_locked(store);
                            let alert = build_completed_push_alert(&run);
                            let terminal_ev = run_terminal_hook_event(&run, now_ms);
                            DagTick::Launch(Vec::new(), vec![terminal_ev], vec![alert], true)
                        } else {
                            run.status = WorkflowRunStatus::Paused;
                            run.pause_reason =
                                "No runnable DAG steps remaining — review dependencies".to_string();
                            run.updated_at_ms = now_ms;
                            let _ = upsert_workflow_run(store, &run);
                            self.rebuild_auto_approve_sessions_locked(store);
                            let alert = build_pause_push_alert(&run);
                            DagTick::Launch(Vec::new(), Vec::new(), vec![alert], true)
                        }
                    }
                }
            };

            match tick {
                DagTick::Done => return,
                DagTick::RunTaskStatus {
                    step_idx,
                    feature_id,
                    task_id,
                    target_status,
                } => {
                    let res = match self.task_hook() {
                        Some(hook) => hook.on_update_task_status(
                            &feature_id,
                            &task_id,
                            &target_status,
                            run_id,
                            now_ms,
                        ),
                        None => Ok(false),
                    };
                    let mut failed_err = None;
                    {
                        let _guard = self.lock_mu();
                        if let Ok(Some(mut run)) =
                            get_workflow_run(&self.inner.paths, store, run_id)
                            && let Some(step) = run.steps.get_mut(step_idx)
                        {
                            match res {
                                Ok(true) => {
                                    step.started_at_ms = Some(now_ms);
                                    step.finished_at_ms = Some(now_ms);
                                    step.error_message.clear();
                                    step.note.clear();
                                    step.status = WorkflowStepStatus::Completed;
                                }
                                Ok(false) => {
                                    step.started_at_ms = Some(now_ms);
                                    step.finished_at_ms = Some(now_ms);
                                    step.error_message.clear();
                                    step.status = WorkflowStepStatus::Skipped;
                                    step.note = NOTE_NO_LINKED_TASK.to_string();
                                }
                                Err(err) => {
                                    failed_err = Some(err.to_string());
                                }
                            }
                            run.updated_at_ms = now_ms;
                            let _ = upsert_workflow_run(store, &run);
                        }
                    }
                    self.notify_state_changed();
                    if let Some(msg) = failed_err {
                        self.handle_dag_step_failure(
                            run_id,
                            step_idx,
                            FailureReason::Transient,
                            &msg,
                            now_ms,
                        );
                        return;
                    }
                }
                DagTick::Launch(launches, hook_events, pushes, notify) => {
                    if notify {
                        self.notify_state_changed();
                    }
                    self.emit_hook_events(hook_events);
                    for alert in pushes {
                        self.send_push(alert);
                    }
                    if launches.is_empty() {
                        return;
                    }
                    for launch in launches {
                        match launch {
                            DagStepLaunch::Agent(job) => self.spawn_dag_agent_worker(*job),
                            DagStepLaunch::Evaluate {
                                run_id,
                                step_index,
                                now_ms,
                            } => self.spawn_evaluate_worker(run_id, step_index, true, now_ms),
                            DagStepLaunch::RunScript {
                                run_id,
                                step_index,
                                now_ms,
                            } => self.spawn_run_script_worker(run_id, step_index, true, now_ms),
                        }
                    }
                    return;
                }
            }
        }
    }

    fn spawn_dag_agent_worker(&self, job: DagAgentJob) {
        let engine = self.clone();
        let run_id_err = job.run_id.clone();
        let step_idx_err = job.step_index;
        let seq_err = job.seq;
        let mut guard = self.lock_mu();
        if guard.closed {
            guard.dag_in_flight.remove(&(job.run_id, job.step_index));
            return;
        }
        guard.workers.retain(|h| !h.is_finished());
        match std::thread::Builder::new()
            .name("workflow-dag-step".to_string())
            .spawn(move || {
                engine.execute_dag_agent_job(job);
            }) {
            Ok(handle) => guard.workers.push(handle),
            Err(err) => {
                if guard
                    .dag_in_flight
                    .get(&(run_id_err.clone(), step_idx_err))
                    .is_some_and(|d| d.seq == seq_err)
                {
                    guard
                        .dag_in_flight
                        .remove(&(run_id_err.clone(), step_idx_err));
                }
                drop(guard);
                self.handle_dag_step_failure(
                    &run_id_err,
                    step_idx_err,
                    FailureReason::Transient,
                    &format!("Failed to spawn DAG step worker: {err}"),
                    current_epoch_ms(),
                );
            }
        }
    }

    fn execute_dag_agent_job(&self, job: DagAgentJob) {
        let Some(ref runner) = self.inner.runner else {
            self.finish_dag_agent_dispatch(
                job,
                Err(WorkflowError::RunnerUnavailable(
                    "Workflow session runner unavailable".to_string(),
                )),
            );
            return;
        };

        let (workspace_path, worktree_info) = if job.worktree_isolated {
            let repo_root = Path::new(&job.repo_root);
            let existing_path = PathBuf::from(&job.existing_wt_path);
            let handle_res = if !job.existing_wt_path.trim().is_empty() && existing_path.exists() {
                Ok(WorktreeHandle {
                    path: existing_path,
                    branch: job.existing_wt_branch.clone(),
                })
            } else {
                prepare_step_worktree(repo_root, &job.run_id, &job.step_id, &job.feature_branch)
                    .map_err(|err| WorkflowError::InvalidInput {
                        code: "git_worktree_unavailable",
                        message: format!("Failed to prepare step worktree: {err}"),
                    })
            };
            let handle = match handle_res {
                Ok(h) => h,
                Err(err) => {
                    self.finish_dag_agent_dispatch(job, Err(err));
                    return;
                }
            };
            let wt_path_str = handle.path.to_string_lossy().to_string();
            if let Some(ref store) = self.inner.settings_store {
                let _guard = self.lock_mu();
                if let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, &job.run_id)
                    && let Some(step) = run.steps.get_mut(job.step_index)
                {
                    step.worktree_path = wt_path_str.clone();
                    step.worktree_branch = handle.branch.clone();
                    let _ = upsert_workflow_run(store, &run);
                }
            }
            let wt_info = crate::models::SessionWorktreeInfo {
                repo_root: job.repo_root.clone(),
                worktree_path: wt_path_str.clone(),
                worktree_branch: handle.branch,
                base_branch: job.feature_branch.clone(),
            };
            (wt_path_str, Some(wt_info))
        } else if job.use_integration_cwd {
            match integration_worktree_path(&job.repo_root, &job.run_id) {
                Ok(p) => {
                    let wt_path_str = p.to_string_lossy().to_string();
                    let wt_info = crate::models::SessionWorktreeInfo {
                        repo_root: job.repo_root.clone(),
                        worktree_path: wt_path_str.clone(),
                        worktree_branch: job.feature_branch.clone(),
                        base_branch: String::new(),
                    };
                    (wt_path_str, Some(wt_info))
                }
                Err(_) => (job.repo_root.clone(), None),
            }
        } else {
            (job.repo_root.clone(), None)
        };

        let res = runner.start_new_session(WorkflowStartSessionParams {
            workflow_run_id: job.run_id.clone(),
            agent_type: job.agent_type.clone(),
            workspace_path,
            prompt: job.prompt.clone(),
            attachments: job.attachments.clone(),
            model: job.model.clone(),
            hidden_context: job.hidden_context.clone(),
            session_title: job.session_title.clone(),
            parent_session_id: None,
            group_id: job.group_id.clone(),
            worktree: worktree_info,
        });
        self.finish_dag_agent_dispatch(job, res);
    }

    fn finish_dag_agent_dispatch(&self, job: DagAgentJob, result: Result<String, WorkflowError>) {
        let Some(ref store) = self.inner.settings_store else {
            return;
        };
        let now_ms = current_epoch_ms();
        let mut cache = self.new_session_cache();
        if let Ok(ref raw_sid) = result {
            let trimmed = raw_sid.trim();
            if !trimmed.is_empty() {
                self.populate_cache(&mut cache, &[trimmed.to_string()], true);
            }
        }

        enum PostDagDispatch {
            None,
            NotifyOnly(Vec<TaskHookEvent>, bool),
            Fail(Vec<TaskHookEvent>, String),
            Complete(Vec<TaskHookEvent>, String, String, String),
        }

        let outcome = {
            let mut guard = self.lock_mu();
            let key = (job.run_id.clone(), job.step_index);
            let Some(mut in_flight) = guard.dag_in_flight.remove(&key) else {
                return;
            };
            if guard.closed || in_flight.seq != job.seq {
                return;
            }
            let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, &job.run_id) else {
                return;
            };
            if run.status == WorkflowRunStatus::Cancelled || job.step_index >= run.steps.len() {
                return;
            }

            let mut hook_events = Vec::new();
            let mut bound_new_sid = false;
            if let Ok(ref raw_sid) = result {
                let new_sid = raw_sid.trim().to_string();
                prune_early_unmatched_locked(&mut guard);
                if !new_sid.is_empty()
                    && let Some((_, ev)) = guard.early_unmatched_events.remove(&new_sid)
                {
                    match ev {
                        EarlySessionEvent::Completed { output, raw_output } => {
                            in_flight.early_completed = true;
                            in_flight.early_completed_output = Some(output);
                            in_flight.early_completed_raw_output = raw_output;
                        }
                        EarlySessionEvent::Stopped => in_flight.early_stopped = true,
                        EarlySessionEvent::Error(msg) => {
                            if in_flight.early_error.is_none() {
                                in_flight.early_error = Some(msg);
                            }
                        }
                    }
                }
                if !new_sid.is_empty() {
                    guard.recent_sync_completed.remove(&new_sid);
                    run.steps[job.step_index].session_id = new_sid.clone();
                    run.current_session_id = new_sid.clone();
                    append_unique_string(&mut run.session_ids, &new_sid);
                    run.updated_at_ms = now_ms;
                    let _ = upsert_workflow_run(store, &run);
                    self.rebuild_auto_approve_sessions_locked(store);
                    bound_new_sid = true;
                    if !run.is_feature_spec_draft {
                        hook_events.push(TaskHookEvent::StepSessionLinked {
                            feature_id: run.feature_id.clone(),
                            task_id: effective_step_task_id(&run, job.step_index),
                            run_id: run.id.clone(),
                            is_planning: run.is_feature_planning,
                            session_id: new_sid,
                            now_ms,
                        });
                    }
                }
            }

            if in_flight.early_stopped {
                let step = &mut run.steps[job.step_index];
                step.status = WorkflowStepStatus::Failed;
                step.error_message = ERR_MSG_MANUAL_STOP.to_string();
                step.finished_at_ms = Some(now_ms);
                run.status = WorkflowRunStatus::Paused;
                run.pause_reason = PAUSE_REASON_MANUAL_STOP.to_string();
                run.updated_at_ms = now_ms;
                let _ = upsert_workflow_run(store, &run);
                self.rebuild_auto_approve_sessions_locked(store);
                PostDagDispatch::NotifyOnly(hook_events, false)
            } else if result.is_err() || in_flight.early_error.is_some() {
                let err_msg = match result {
                    Err(err) => err.to_string(),
                    Ok(_) => in_flight
                        .early_error
                        .unwrap_or_else(|| ERR_MSG_SESSION_ERROR.to_string()),
                };
                PostDagDispatch::Fail(hook_events, err_msg)
            } else {
                let new_sid = match result {
                    Ok(s) => s.trim().to_string(),
                    Err(_) => String::new(),
                };
                let sess_opt = cache.get_session(&new_sid);
                if let Some(ref sess) = sess_opt
                    && sess.status == SessionStatus::Error
                {
                    let err_msg = first_non_empty(&[&sess.summary, ERR_MSG_SESSION_ERROR]);
                    PostDagDispatch::Fail(hook_events, err_msg)
                } else if in_flight.early_completed
                    || sess_opt
                        .as_ref()
                        .is_some_and(|s| s.status == SessionStatus::Idle)
                {
                    if !in_flight.early_completed && !new_sid.is_empty() {
                        record_recent_sync_completed_locked(&mut guard, &new_sid);
                    }
                    let (output, hook_output) = resolve_step_completion_outputs(
                        &in_flight,
                        &cache,
                        &run,
                        &new_sid,
                        sess_opt.as_ref(),
                    );
                    guard.dag_finalizing.insert(key);
                    PostDagDispatch::Complete(hook_events, new_sid, output, hook_output)
                } else if bound_new_sid && run.status.is_active() && run.auto_approve {
                    PostDagDispatch::NotifyOnly(hook_events, true)
                } else {
                    PostDagDispatch::None
                }
            }
        };

        match outcome {
            PostDagDispatch::None => {}
            PostDagDispatch::NotifyOnly(hook_events, sweep) => {
                self.notify_state_changed();
                self.emit_hook_events(hook_events);
                if sweep {
                    self.sweep_auto_approve();
                }
            }
            PostDagDispatch::Fail(hook_events, err_msg) => {
                self.emit_hook_events(hook_events);
                self.handle_dag_step_failure(
                    &job.run_id,
                    job.step_index,
                    classify_failure_reason(&err_msg),
                    &err_msg,
                    now_ms,
                );
            }
            PostDagDispatch::Complete(hook_events, sid, output, hook_output) => {
                self.emit_hook_events(hook_events);
                self.complete_dag_step_after_session(
                    &job.run_id,
                    job.step_index,
                    &sid,
                    output,
                    hook_output,
                    now_ms,
                );
            }
        }
    }

    fn complete_dag_step_after_session(
        &self,
        run_id: &str,
        step_index: usize,
        _session_id: &str,
        output: String,
        hook_output: String,
        now_ms: i64,
    ) {
        enum PostFinalize {
            Advance,
            Fail(FailureReason, String),
            Conflict(crate::worktree::ConflictSummary),
        }

        let post_action = {
            let _finalizing_guard = DagFinalizingGuard {
                engine: self.clone(),
                key: (run_id.to_string(), step_index),
            };
            let Some(ref store) = self.inner.settings_store else {
                return;
            };

            let snapshot = {
                let _guard = self.lock_mu();
                let Ok(Some(run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                    return;
                };
                let Some(step) = run.steps.get(step_index) else {
                    return;
                };
                if run.status == WorkflowRunStatus::Cancelled {
                    return;
                }
                (
                    step.spec.kind,
                    step.spec.id.clone(),
                    step.spec.worktree_isolated,
                    step.spec.injected_by_supervisor,
                    step.spec.hidden_context.clone(),
                    run.workspace_path.clone(),
                    run.feature_branch.clone(),
                    step.worktree_path.clone(),
                    step.worktree_branch.clone(),
                    has_pending_checkpoint_gate(&run.steps, step_index),
                    run.evaluation_report.clone(),
                    run.execution_policy.evaluate_commands.clone(),
                )
            };

            let (
                step_kind,
                step_id,
                worktree_isolated,
                injected_by_supervisor,
                hidden_context,
                workspace_path,
                feature_branch,
                wt_path,
                wt_branch,
                gated_by_checkpoint,
                existing_report,
                eval_commands,
            ) = snapshot;

            if step_kind == WorkflowStepKind::EvaluateResult {
                let final_report = append_ai_review_report(&existing_report, &output);
                let completed_ev = {
                    let _guard = self.lock_mu();
                    let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id)
                    else {
                        return;
                    };
                    run.evaluation_report = final_report.clone();
                    let ev = complete_dag_step_locked(
                        &mut run,
                        step_index,
                        final_report.clone(),
                        final_report,
                        false,
                        now_ms,
                    );
                    let _ = upsert_workflow_run(store, &run);
                    self.rebuild_auto_approve_sessions_locked(store);
                    ev
                };
                self.notify_state_changed();
                self.emit_hook_events(vec![completed_ev]);
                PostFinalize::Advance
            } else if let Some(target_step_id) =
                hidden_context.strip_prefix(CONFLICT_RESOLVE_MARKER)
            {
                let target_id = target_step_id.trim();
                let (target_wt_path, target_wt_branch) = {
                    let _guard = self.lock_mu();
                    let Ok(Some(run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                        return;
                    };
                    run.steps
                        .iter()
                        .find(|s| s.spec.id.trim() == target_id)
                        .map(|s| (s.worktree_path.clone(), s.worktree_branch.clone()))
                        .unwrap_or_default()
                };

                let integration_path = match integration_worktree_path(&workspace_path, run_id) {
                    Ok(p) => p,
                    Err(err) => {
                        let msg = err.to_string();
                        drop(_finalizing_guard);
                        self.handle_dag_step_failure(
                            run_id,
                            step_index,
                            FailureReason::ScopeViolation,
                            &msg,
                            now_ms,
                        );
                        return;
                    }
                };
                let (_, dirty) =
                    current_branch_and_dirty(&integration_path).unwrap_or((String::new(), true));
                if dirty {
                    let merge_lock = self.dag_merge_lock(run_id);
                    let _merge_guard = merge_lock
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let _ = abort_merge(&integration_path);
                    drop(_merge_guard);
                    drop(_finalizing_guard);
                    self.handle_dag_step_failure(
                        run_id,
                        step_index,
                        FailureReason::ScopeViolation,
                        "Auto-resolve left uncommitted or conflicted files in integration worktree",
                        now_ms,
                    );
                    return;
                }
                if !target_wt_branch.trim().is_empty()
                    && !branch_is_ancestor_of_head(&integration_path, &target_wt_branch)
                {
                    drop(_finalizing_guard);
                    self.handle_dag_step_failure(
                        run_id,
                        step_index,
                        FailureReason::ScopeViolation,
                        &format!(
                            "Auto-resolve did not merge branch '{target_wt_branch}' into integration HEAD"
                        ),
                        now_ms,
                    );
                    return;
                }
                if !eval_commands.is_empty() {
                    let (passed, _report, detail) =
                        run_evaluate_commands(&integration_path, &eval_commands);
                    if !passed {
                        drop(_finalizing_guard);
                        self.handle_dag_step_failure(
                            run_id,
                            step_index,
                            FailureReason::VerificationFailed,
                            &detail,
                            now_ms,
                        );
                        return;
                    }
                }
                // Remove step worktree and branch OUTSIDE `WorkflowEngine::mu`.
                if !target_wt_path.trim().is_empty() {
                    let handle = WorktreeHandle {
                        path: PathBuf::from(&target_wt_path),
                        branch: target_wt_branch.clone(),
                    };
                    let _ = remove_worktree_and_branch(Path::new(&workspace_path), &handle, true);
                }
                let completed_ev = {
                    let _guard = self.lock_mu();
                    let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id)
                    else {
                        return;
                    };
                    if let Some(target) =
                        run.steps.iter_mut().find(|s| s.spec.id.trim() == target_id)
                    {
                        target.worktree_path.clear();
                        target.worktree_branch.clear();
                        target.merged_into_feature = true;
                    }
                    let ev = complete_dag_step_locked(
                        &mut run,
                        step_index,
                        output,
                        hook_output,
                        true,
                        now_ms,
                    );
                    let _ = upsert_workflow_run(store, &run);
                    self.rebuild_auto_approve_sessions_locked(store);
                    ev
                };
                self.notify_state_changed();
                self.emit_hook_events(vec![completed_ev]);
                PostFinalize::Advance
            } else {
                let mut already_finalized_ev: Option<TaskHookEvent> = None;
                let mut conflict_outcome = None;
                let mut failure_outcome = None;
                if worktree_isolated && !wt_path.trim().is_empty() && !wt_branch.trim().is_empty() {
                    let commit_msg = format!("chore(workflow): step {step_id}");
                    if let Err(err) = commit_all_if_dirty(Path::new(&wt_path), &commit_msg) {
                        failure_outcome = Some((
                            FailureReason::Transient,
                            format!("Failed to commit step worktree: {err}"),
                        ));
                    } else if !gated_by_checkpoint {
                        match integration_worktree_path(&workspace_path, run_id) {
                            Err(err) => {
                                failure_outcome = Some((FailureReason::Transient, err.to_string()));
                            }
                            Ok(integration_path) => {
                                // Strict lock order: acquire `merge_lock` BEFORE `mu`.
                                let merge_lock = self.dag_merge_lock(run_id);
                                let merge_guard = merge_lock
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                let merge_plan = {
                                    let _guard = self.lock_mu();
                                    match get_workflow_run(&self.inner.paths, store, run_id) {
                                        Ok(Some(run)) => match run.steps.get(step_index) {
                                            Some(step)
                                                if !step.merged_into_feature
                                                    && !step.worktree_branch.trim().is_empty()
                                                    && !has_active_conflict_resolve(&run) =>
                                            {
                                                Some((
                                                    step.worktree_path.clone(),
                                                    step.worktree_branch.clone(),
                                                ))
                                            }
                                            _ => None,
                                        },
                                        _ => None,
                                    }
                                };
                                if let Some((fresh_wt_path, fresh_wt_branch)) = merge_plan {
                                    let res = merge_step_into_integration(
                                        &integration_path,
                                        &fresh_wt_branch,
                                    );
                                    if matches!(res, Ok(MergeOutcome::Conflict(_))) {
                                        let _ = abort_merge(&integration_path);
                                    }
                                    match res {
                                        Ok(MergeOutcome::Merged) => {
                                            let ev_opt = {
                                                let _guard = self.lock_mu();
                                                if let Ok(Some(mut run)) = get_workflow_run(
                                                    &self.inner.paths,
                                                    store,
                                                    run_id,
                                                ) {
                                                    if let Some(step) =
                                                        run.steps.get_mut(step_index)
                                                    {
                                                        step.worktree_path.clear();
                                                        step.worktree_branch.clear();
                                                    }
                                                    let ev = complete_dag_step_locked(
                                                        &mut run,
                                                        step_index,
                                                        output.clone(),
                                                        hook_output.clone(),
                                                        true,
                                                        now_ms,
                                                    );
                                                    let _ = upsert_workflow_run(store, &run);
                                                    self.rebuild_auto_approve_sessions_locked(
                                                        store,
                                                    );
                                                    Some(ev)
                                                } else {
                                                    None
                                                }
                                            };
                                            drop(merge_guard);
                                            if !fresh_wt_path.trim().is_empty() {
                                                let handle = WorktreeHandle {
                                                    path: PathBuf::from(&fresh_wt_path),
                                                    branch: fresh_wt_branch,
                                                };
                                                let _ = remove_worktree_and_branch(
                                                    Path::new(&workspace_path),
                                                    &handle,
                                                    true,
                                                );
                                            }
                                            already_finalized_ev = ev_opt;
                                        }
                                        Ok(MergeOutcome::Conflict(summary)) => {
                                            drop(merge_guard);
                                            conflict_outcome = Some(summary);
                                        }
                                        Err(err) => {
                                            drop(merge_guard);
                                            failure_outcome = Some((
                                                FailureReason::Transient,
                                                format!("Failed to merge step worktree: {err}"),
                                            ));
                                        }
                                    }
                                } else {
                                    drop(merge_guard);
                                }
                            }
                        }
                    }
                } else if injected_by_supervisor && !feature_branch.trim().is_empty() {
                    match integration_worktree_path(&workspace_path, run_id) {
                        Err(err) => {
                            failure_outcome = Some((FailureReason::Transient, err.to_string()));
                        }
                        Ok(integration_path) => {
                            // Hold `merge_lock` (with `mu` unlocked) so committing fix edits
                            // cannot race with concurrent branch merges into the integration worktree.
                            let merge_lock = self.dag_merge_lock(run_id);
                            let _merge_guard = merge_lock
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            let commit_msg = format!("chore(workflow): fix step {step_id}");
                            if let Err(err) = commit_all_if_dirty(&integration_path, &commit_msg) {
                                failure_outcome = Some((
                                    FailureReason::Transient,
                                    format!(
                                        "Failed to commit fix step in integration worktree: {err}"
                                    ),
                                ));
                            }
                        }
                    }
                }

                if let Some((reason, msg)) = failure_outcome {
                    PostFinalize::Fail(reason, msg)
                } else if let Some(summary) = conflict_outcome {
                    {
                        let _guard = self.lock_mu();
                        if let Ok(Some(mut run)) =
                            get_workflow_run(&self.inner.paths, store, run_id)
                        {
                            let _ = complete_dag_step_locked(
                                &mut run,
                                step_index,
                                output,
                                hook_output,
                                false,
                                now_ms,
                            );
                            let _ = upsert_workflow_run(store, &run);
                        }
                    }
                    PostFinalize::Conflict(summary)
                } else if let Some(completed_ev) = already_finalized_ev {
                    self.notify_state_changed();
                    self.emit_hook_events(vec![completed_ev]);
                    PostFinalize::Advance
                } else {
                    let completed_ev = {
                        let _guard = self.lock_mu();
                        let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id)
                        else {
                            return;
                        };
                        let ev = complete_dag_step_locked(
                            &mut run,
                            step_index,
                            output,
                            hook_output,
                            false,
                            now_ms,
                        );
                        let _ = upsert_workflow_run(store, &run);
                        self.rebuild_auto_approve_sessions_locked(store);
                        ev
                    };

                    self.notify_state_changed();
                    self.emit_hook_events(vec![completed_ev]);
                    PostFinalize::Advance
                }
            }
        };

        // `_finalizing_guard` is guaranteed dropped before any re-entrant scheduling or failure call.
        match post_action {
            PostFinalize::Advance => self.schedule_dag_after_effects(run_id, now_ms),
            PostFinalize::Fail(reason, msg) => {
                self.handle_dag_step_failure(run_id, step_index, reason, &msg, now_ms);
            }
            PostFinalize::Conflict(summary) => {
                self.handle_dag_merge_conflict(run_id, step_index, summary, now_ms);
            }
        }
    }

    fn handle_dag_step_failure(
        &self,
        run_id: &str,
        step_index: usize,
        reason: FailureReason,
        err_msg: &str,
        now_ms: i64,
    ) {
        let Some(ref store) = self.inner.settings_store else {
            return;
        };

        let action = {
            let mut guard = self.lock_mu();
            let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                return;
            };
            if run.status == WorkflowRunStatus::Cancelled || step_index >= run.steps.len() {
                return;
            }
            let step_id = run.steps[step_index].spec.id.clone();
            let attempts_used = run.steps[step_index].attempts.saturating_sub(1);
            let current_agent = run.steps[step_index]
                .spec
                .agent_type
                .clone()
                .or_else(|| Some(run.default_agent.clone()));
            let tried_agents = guard
                .dag_tried_agents
                .get(&(run_id.to_string(), step_index))
                .cloned()
                .unwrap_or_default();
            let step_fallbacks = run.steps[step_index].spec.fallback_agents.clone();

            let ctx = FailureContext {
                step_id: step_id.clone(),
                reason,
                attempts_used,
                fix_steps_used: run.fix_steps_used,
                current_agent: current_agent.clone(),
                tried_agents,
                step_fallbacks,
            };
            let decision = decide_supervisor_action(&run.execution_policy, &ctx);
            let event_msg = match &decision {
                SupervisorDecision::Retry => {
                    format!("Retrying step '{step_id}' after error: {err_msg}")
                }
                SupervisorDecision::FallbackAgent(agent) => {
                    format!(
                        "Falling back step '{step_id}' to agent '{}'",
                        agent.as_str()
                    )
                }
                SupervisorDecision::InjectFixStep { reason } => reason.clone(),
                SupervisorDecision::AutoResolveConflict { files } => {
                    format!("Auto-resolving minor conflict in {}", files.join(", "))
                }
                SupervisorDecision::PauseForUser { reason } => reason.clone(),
            };
            record_supervisor_event(
                &mut run,
                &step_id,
                decision.event_kind(),
                &event_msg,
                now_ms,
            );

            match decision {
                SupervisorDecision::Retry => {
                    let step = &mut run.steps[step_index];
                    step.status = WorkflowStepStatus::Pending;
                    step.error_message = err_msg.to_string();
                    step.pending_retry_note = format!("Previous attempt failed: {err_msg}");
                    step.finished_at_ms = None;
                    run.updated_at_ms = now_ms;
                    let _ = upsert_workflow_run(store, &run);
                    DagFailureAction::Reschedule
                }
                SupervisorDecision::FallbackAgent(next_agent) => {
                    if let Some(prev) = current_agent {
                        let entry = guard
                            .dag_tried_agents
                            .entry((run_id.to_string(), step_index))
                            .or_default();
                        if !entry.contains(&prev) {
                            entry.push(prev);
                        }
                    }
                    let step = &mut run.steps[step_index];
                    step.spec.agent_type = Some(next_agent);
                    step.status = WorkflowStepStatus::Pending;
                    step.error_message = err_msg.to_string();
                    step.pending_retry_note = format!("Previous agent failed: {err_msg}");
                    step.finished_at_ms = None;
                    run.updated_at_ms = now_ms;
                    let _ = upsert_workflow_run(store, &run);
                    DagFailureAction::Reschedule
                }
                SupervisorDecision::InjectFixStep { reason: fix_reason } => {
                    run.fix_steps_used = run.fix_steps_used.saturating_add(1);
                    let fix_id = super::models::next_step_id(now_ms);
                    let parent_deps = run.steps[step_index].spec.depends_on.clone();
                    run.steps[step_index].spec.depends_on = vec![fix_id.clone()];
                    run.steps[step_index].status = WorkflowStepStatus::Pending;
                    run.steps[step_index].error_message = err_msg.to_string();
                    run.steps[step_index].finished_at_ms = None;
                    run.steps.push(WorkflowStepRun {
                        spec: WorkflowStepSpec {
                            id: fix_id,
                            title: format!("Supervisor fix: {step_id}"),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: format!(
                                "Fix the verification failure reported for step '{step_id}'.\n\nReason:\n{fix_reason}\n\nFailure output:\n{err_msg}"
                            ),
                            session_mode: Some(WorkflowSessionMode::New),
                            depends_on: parent_deps,
                            worktree_isolated: false,
                            injected_by_supervisor: true,
                            ..Default::default()
                        },
                        status: WorkflowStepStatus::Pending,
                        ..Default::default()
                    });
                    run.updated_at_ms = now_ms;
                    let _ = upsert_workflow_run(store, &run);
                    DagFailureAction::Reschedule
                }
                SupervisorDecision::AutoResolveConflict { .. }
                | SupervisorDecision::PauseForUser { .. } => self.apply_dag_pause_for_user_locked(
                    store, &mut run, step_index, err_msg, &event_msg, now_ms,
                ),
            }
        };

        self.execute_dag_failure_action(run_id, action, now_ms);
    }

    fn apply_dag_pause_for_user_locked(
        &self,
        store: &SettingsStore,
        run: &mut WorkflowRun,
        step_index: usize,
        err_msg: &str,
        pause_reason: &str,
        now_ms: i64,
    ) -> DagFailureAction {
        let step_id = run.steps[step_index].spec.id.clone();
        let task_id = effective_step_task_id(run, step_index);
        let msg = first_non_empty(&[err_msg, ERR_MSG_SESSION_ERROR]);
        {
            let step = &mut run.steps[step_index];
            step.status = WorkflowStepStatus::Failed;
            step.error_message = msg.clone();
            step.finished_at_ms = Some(now_ms);
        }
        let failed_conflict_target = run.steps[step_index]
            .spec
            .hidden_context
            .strip_prefix(CONFLICT_RESOLVE_MARKER)
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty());
        let abort_integration_path = failed_conflict_target
            .as_ref()
            .and_then(|_| integration_worktree_path(&run.workspace_path, &run.id).ok());
        if let Some(ref target_id) = failed_conflict_target
            && let Some(target_idx) = run
                .steps
                .iter()
                .position(|s| s.spec.id.trim() == target_id.as_str())
        {
            let target = &mut run.steps[target_idx];
            target.status = WorkflowStepStatus::Failed;
            target.error_message = format!("Conflict resolution failed: {msg}");
            target.finished_at_ms = Some(now_ms);
            target.worktree_branch.clear();
            target.worktree_path.clear();
        }
        let failed_ev = TaskHookEvent::StepFailed {
            feature_id: run.feature_id.clone(),
            task_id,
            run_id: run.id.clone(),
            is_planning: run.is_feature_planning,
            is_spec_draft: run.is_feature_spec_draft,
            error_message: msg.clone(),
            now_ms,
        };

        if run.execution_policy.failure_policy == FailurePolicy::FailFast {
            let mut stop_sessions = Vec::new();
            for (i, st) in run.steps.iter_mut().enumerate() {
                if i == step_index {
                    continue;
                }
                if st.status == WorkflowStepStatus::Running {
                    let sid = st.session_id.trim();
                    if !sid.is_empty() {
                        stop_sessions.push(sid.to_string());
                    }
                } else if st.status == WorkflowStepStatus::Pending {
                    st.status = WorkflowStepStatus::Skipped;
                    st.note = format!("Skipped (fail_fast) after step '{step_id}' failed");
                    st.finished_at_ms = Some(now_ms);
                }
            }
            run.status = WorkflowRunStatus::Paused;
            run.pause_reason = pause_reason.to_string();
            run.updated_at_ms = now_ms;
            let _ = upsert_workflow_run(store, run);
            self.rebuild_auto_approve_sessions_locked(store);
            let alert = build_pause_push_alert(run);
            DagFailureAction::Pause {
                stop_sessions,
                hook_events: vec![failed_ev],
                alert: Box::new(alert),
                abort_integration_path,
            }
        } else {
            let specs: Vec<WorkflowStepSpec> = run.steps.iter().map(|s| s.spec.clone()).collect();
            let mut skip_indices = transitive_dependents(&specs, &step_id);
            if let Some(ref target_id) = failed_conflict_target {
                skip_indices.extend(transitive_dependents(&specs, target_id));
                skip_indices.sort_unstable();
                skip_indices.dedup();
            }
            let failed_ref = failed_conflict_target.as_deref().unwrap_or(&step_id);
            for dep_idx in skip_indices {
                if let Some(dep) = run.steps.get_mut(dep_idx)
                    && dep.status == WorkflowStepStatus::Pending
                {
                    dep.status = WorkflowStepStatus::Skipped;
                    dep.note = format!("Skipped because dependency '{failed_ref}' failed: {msg}");
                    dep.finished_at_ms = Some(now_ms);
                }
            }
            run.updated_at_ms = now_ms;
            let _ = upsert_workflow_run(store, run);
            self.rebuild_auto_approve_sessions_locked(store);
            DagFailureAction::ContinueAfterPauseDecision {
                hook_events: vec![failed_ev],
                abort_integration_path,
            }
        }
    }

    fn abort_integration_merge_if_needed(&self, run_id: &str, path: Option<PathBuf>) {
        let Some(integration_path) = path else {
            return;
        };
        if !integration_path.exists() {
            return;
        }
        let merge_lock = self.dag_merge_lock(run_id);
        let _merge_guard = merge_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = abort_merge(&integration_path);
    }

    fn execute_dag_failure_action(&self, run_id: &str, action: DagFailureAction, now_ms: i64) {
        match action {
            DagFailureAction::Reschedule => {
                self.notify_state_changed();
                self.advance_dag_run_loop(run_id, now_ms);
            }
            DagFailureAction::ContinueAfterPauseDecision {
                hook_events,
                abort_integration_path,
            } => {
                self.abort_integration_merge_if_needed(run_id, abort_integration_path);
                self.notify_state_changed();
                self.emit_hook_events(hook_events);
                self.schedule_dag_after_effects(run_id, now_ms);
            }
            DagFailureAction::Pause {
                stop_sessions,
                hook_events,
                alert,
                abort_integration_path,
            } => {
                if let Some(ref runner) = self.inner.runner {
                    for sid in stop_sessions {
                        let _ = runner.stop_session(&sid);
                    }
                }
                self.abort_integration_merge_if_needed(run_id, abort_integration_path);
                self.notify_state_changed();
                self.emit_hook_events(hook_events);
                self.send_push(*alert);
            }
        }
    }

    fn spawn_evaluate_worker(&self, run_id: String, step_index: usize, is_dag: bool, now_ms: i64) {
        let engine = self.clone();
        let run_id_for_thread = run_id.clone();
        let mut guard = self.lock_mu();
        if guard.closed {
            return;
        }
        guard.workers.retain(|h| !h.is_finished());
        match std::thread::Builder::new()
            .name("workflow-evaluate".to_string())
            .spawn(move || {
                engine.execute_evaluate_result_step(&run_id_for_thread, step_index, is_dag, now_ms);
            }) {
            Ok(handle) => guard.workers.push(handle),
            Err(err) => {
                let msg = format!("Failed to spawn evaluate worker: {err}");
                drop(guard);
                if is_dag {
                    self.handle_dag_step_failure(
                        &run_id,
                        step_index,
                        FailureReason::Transient,
                        &msg,
                        now_ms,
                    );
                } else if let Some(ref store) = self.inner.settings_store {
                    let (alert, events) = {
                        let _g = self.lock_mu();
                        let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, &run_id)
                        else {
                            return;
                        };
                        let res = fail_step_and_run_locked(&mut run, step_index, &msg, now_ms);
                        let _ = upsert_workflow_run(store, &run);
                        res
                    };
                    self.notify_state_changed();
                    self.emit_hook_events(events.to_vec());
                    self.send_push(alert);
                }
            }
        }
    }

    fn spawn_run_script_worker(
        &self,
        run_id: String,
        step_index: usize,
        is_dag: bool,
        now_ms: i64,
    ) {
        let engine = self.clone();
        let run_id_for_thread = run_id.clone();
        let mut guard = self.lock_mu();
        if guard.closed {
            return;
        }
        guard.workers.retain(|h| !h.is_finished());
        match std::thread::Builder::new()
            .name("workflow-run-script".to_string())
            .spawn(move || {
                engine.execute_run_script_step(&run_id_for_thread, step_index, is_dag, now_ms);
            }) {
            Ok(handle) => guard.workers.push(handle),
            Err(err) => {
                let msg = format!("Failed to spawn run_script worker: {err}");
                drop(guard);
                self.fail_run_script_step(&run_id, step_index, is_dag, &msg, now_ms);
            }
        }
    }

    fn execute_run_script_step(&self, run_id: &str, step_index: usize, is_dag: bool, now_ms: i64) {
        let Some(ref store) = self.inner.settings_store else {
            return;
        };
        let (workspace_path, script_id, script_command, script_timeout_secs) = {
            let _guard = self.lock_mu();
            let Ok(Some(run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                return;
            };
            if run.status == WorkflowRunStatus::Cancelled || step_index >= run.steps.len() {
                return;
            }
            let spec = &run.steps[step_index].spec;
            (
                run.workspace_path.clone(),
                spec.script_id.clone(),
                spec.script_command.clone(),
                spec.script_timeout_secs,
            )
        };

        let cwd = integration_worktree_path(&workspace_path, run_id)
            .ok()
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from(&workspace_path));

        let result = match crate::scripts::resolve_script_request(
            store,
            &script_id,
            &script_command,
            &cwd,
            script_timeout_secs,
        ) {
            Ok((req, _name)) => crate::scripts::run_script(&req),
            Err(err) => {
                let detail = err.to_string();
                self.fail_run_script_step(run_id, step_index, is_dag, &detail, now_ms);
                return;
            }
        };

        let summary = result.format_summary();
        if !result.is_success() {
            self.fail_run_script_step(run_id, step_index, is_dag, &summary, now_ms);
            return;
        }

        let completed_ev = {
            let _guard = self.lock_mu();
            let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                return;
            };
            let ev = if is_dag {
                complete_dag_step_locked(
                    &mut run,
                    step_index,
                    summary.clone(),
                    summary,
                    false,
                    now_ms,
                )
            } else {
                complete_step_with_hook_output_locked(
                    &mut run,
                    step_index,
                    summary.clone(),
                    summary,
                    now_ms,
                )
            };
            let _ = upsert_workflow_run(store, &run);
            ev
        };

        self.notify_state_changed();
        self.emit_hook_events(vec![completed_ev]);
        if is_dag {
            self.advance_dag_run_loop(run_id, now_ms);
        } else {
            let mut cache = self.new_session_cache();
            let mut task_cache = TaskStatusCache::default();
            if let Some((_, eff)) =
                self.advance_persisted_run_loop(run_id, now_ms, &mut cache, &mut task_cache)
            {
                self.execute_effects(eff);
            }
        }
    }

    fn fail_run_script_step(
        &self,
        run_id: &str,
        step_index: usize,
        is_dag: bool,
        detail: &str,
        now_ms: i64,
    ) {
        if is_dag {
            self.handle_dag_step_failure(
                run_id,
                step_index,
                FailureReason::VerificationFailed,
                detail,
                now_ms,
            );
            return;
        }
        let Some(ref store) = self.inner.settings_store else {
            return;
        };
        let (alert, events) = {
            let _guard = self.lock_mu();
            let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                return;
            };
            let res = fail_step_and_run_locked(&mut run, step_index, detail, now_ms);
            let _ = upsert_workflow_run(store, &run);
            res
        };
        self.notify_state_changed();
        self.emit_hook_events(events.to_vec());
        self.send_push(alert);
    }

    fn execute_evaluate_result_step(
        &self,
        run_id: &str,
        step_index: usize,
        is_dag: bool,
        now_ms: i64,
    ) {
        let Some(ref store) = self.inner.settings_store else {
            return;
        };
        let (
            workspace_path,
            base_branch,
            feature_branch,
            commands,
            enable_ai_review,
            default_agent,
            model,
        ) = {
            let _guard = self.lock_mu();
            let Ok(Some(run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                return;
            };
            if run.status == WorkflowRunStatus::Cancelled || step_index >= run.steps.len() {
                return;
            }
            (
                run.workspace_path.clone(),
                run.base_branch.clone(),
                run.feature_branch.clone(),
                run.execution_policy.evaluate_commands.clone(),
                run.execution_policy.enable_ai_review,
                run.default_agent.clone(),
                run.steps[step_index].spec.model.clone(),
            )
        };

        let eval_cwd = integration_worktree_path(&workspace_path, run_id)
            .ok()
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from(&workspace_path));

        let (all_passed, report, failed_detail) = run_evaluate_commands(&eval_cwd, &commands);
        if !all_passed {
            {
                let _guard = self.lock_mu();
                if let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id) {
                    run.evaluation_report = report;
                    run.updated_at_ms = now_ms;
                    let _ = upsert_workflow_run(store, &run);
                }
            }
            if is_dag {
                self.handle_dag_step_failure(
                    run_id,
                    step_index,
                    FailureReason::VerificationFailed,
                    &failed_detail,
                    now_ms,
                );
            } else {
                let (alert, events) = {
                    let _guard = self.lock_mu();
                    let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id)
                    else {
                        return;
                    };
                    let res =
                        fail_step_and_run_locked(&mut run, step_index, &failed_detail, now_ms);
                    let _ = upsert_workflow_run(store, &run);
                    res
                };
                self.notify_state_changed();
                self.emit_hook_events(events.to_vec());
                self.send_push(alert);
            }
            return;
        }

        if enable_ai_review && let Some(ref runner) = self.inner.runner {
            let diff_stat = collect_diff_stat(&eval_cwd, &base_branch);
            let prompt = format!(
                "Review the aggregated changes for branch '{feature_branch}'.\n\nCommand verification:\n{report}\n\nDiff summary:\n{diff_stat}\n\nProvide a concise evaluation report highlighting any risks or confirming readiness."
            );
            let model_opt = (!model.trim().is_empty()).then(|| model.trim().to_string());
            let session_title = Some("Evaluate Result AI Review".to_string());
            let eval_cwd_str = eval_cwd.to_string_lossy().to_string();
            let seq = {
                let mut guard = self.lock_mu();
                if guard.closed {
                    return;
                }
                guard.dispatch_seq = guard.dispatch_seq.saturating_add(1);
                let seq = guard.dispatch_seq;
                let in_flight = InFlightDispatch {
                    step_index,
                    seq,
                    session_id: String::new(),
                    is_feature_planning: false,
                    early_completed: false,
                    early_completed_output: None,
                    early_completed_raw_output: None,
                    early_stopped: false,
                    early_error: None,
                };
                if is_dag {
                    guard
                        .dag_in_flight
                        .insert((run_id.to_string(), step_index), in_flight);
                } else {
                    guard
                        .in_flight_dispatch
                        .insert(run_id.to_string(), in_flight);
                }
                if let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id) {
                    run.evaluation_report = report.clone();
                    run.updated_at_ms = now_ms;
                    let _ = upsert_workflow_run(store, &run);
                }
                seq
            };
            let eval_worktree = (eval_cwd != Path::new(&workspace_path)).then(|| {
                crate::models::SessionWorktreeInfo {
                    repo_root: workspace_path.clone(),
                    worktree_path: eval_cwd_str.clone(),
                    worktree_branch: feature_branch.clone(),
                    base_branch: base_branch.clone(),
                }
            });
            let res = runner.start_new_session(WorkflowStartSessionParams {
                workflow_run_id: run_id.to_string(),
                agent_type: default_agent.clone(),
                workspace_path: eval_cwd_str.clone(),
                prompt: prompt.clone(),
                attachments: Vec::new(),
                model: model_opt.clone(),
                hidden_context: None,
                session_title: session_title.clone(),
                parent_session_id: None,
                group_id: None,
                worktree: eval_worktree,
            });
            if is_dag {
                let job = DagAgentJob {
                    run_id: run_id.to_string(),
                    step_index,
                    step_id: format!("eval-{step_index}"),
                    seq,
                    agent_type: default_agent,
                    model: model_opt,
                    hidden_context: None,
                    session_title,
                    group_id: None,
                    repo_root: workspace_path,
                    feature_branch,
                    worktree_isolated: false,
                    use_integration_cwd: true,
                    existing_wt_path: String::new(),
                    existing_wt_branch: String::new(),
                    prompt,
                    attachments: Vec::new(),
                };
                self.finish_dag_agent_dispatch(job, res);
            } else {
                let job = DispatchJob {
                    run_id: run_id.to_string(),
                    step_index,
                    seq,
                    mode: DispatchMode::New,
                    session_id: String::new(),
                    is_feature_planning: false,
                    agent_type: default_agent,
                    model: model_opt,
                    hidden_context: None,
                    session_title,
                    parent_session_id: None,
                    group_id: None,
                    workspace_path: eval_cwd_str,
                    prompt,
                    attachments: Vec::new(),
                };
                self.finish_new_session_dispatch(job, res);
            }
            return;
        }

        let completed_ev = {
            let _guard = self.lock_mu();
            let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, run_id) else {
                return;
            };
            run.evaluation_report = report.clone();
            let ev = if is_dag {
                complete_dag_step_locked(
                    &mut run,
                    step_index,
                    report.clone(),
                    report,
                    false,
                    now_ms,
                )
            } else {
                complete_step_with_hook_output_locked(
                    &mut run,
                    step_index,
                    report.clone(),
                    report,
                    now_ms,
                )
            };
            let _ = upsert_workflow_run(store, &run);
            ev
        };

        self.notify_state_changed();
        self.emit_hook_events(vec![completed_ev]);
        if is_dag {
            self.advance_dag_run_loop(run_id, now_ms);
        } else {
            let mut cache = self.new_session_cache();
            let mut task_cache = TaskStatusCache::default();
            if let Some((_, eff)) =
                self.advance_persisted_run_loop(run_id, now_ms, &mut cache, &mut task_cache)
            {
                self.execute_effects(eff);
            }
        }
    }

    fn try_handle_dag_session_completed(&self, sid: &str, now_ms: i64) -> Option<bool> {
        let store = self.inner.settings_store.as_ref()?;
        enum Found {
            EarlyInFlight,
            RunningStep(String, usize),
            InactiveRunStep(String, usize),
        }
        let found = {
            let mut guard = self.lock_mu();
            if let Some(in_flight) = guard
                .dag_in_flight
                .values_mut()
                .find(|d| d.session_id.trim() == sid)
            {
                in_flight.early_completed = true;
                Some(Found::EarlyInFlight)
            } else {
                let runs = list_workflow_runs(&self.inner.paths, store).ok()?;
                let mut matched = None;
                for run in runs {
                    if !is_dag_run(&run)
                        || !matches!(
                            run.status,
                            WorkflowRunStatus::Running
                                | WorkflowRunStatus::WaitingCheckpoint
                                | WorkflowRunStatus::Paused
                                | WorkflowRunStatus::Failed
                                | WorkflowRunStatus::Cancelled
                        )
                    {
                        continue;
                    }
                    if let Some((idx, _)) = run.steps.iter().enumerate().find(|(_, st)| {
                        st.status == WorkflowStepStatus::Running && st.session_id.trim() == sid
                    }) {
                        let key = (run.id.clone(), idx);
                        if !guard.dag_finalizing.contains(&key) {
                            let is_active = matches!(
                                run.status,
                                WorkflowRunStatus::Running | WorkflowRunStatus::WaitingCheckpoint
                            );
                            if is_active {
                                guard.dag_finalizing.insert(key);
                                matched = Some(Found::RunningStep(run.id, idx));
                            } else {
                                matched = Some(Found::InactiveRunStep(run.id, idx));
                            }
                            break;
                        }
                    }
                }
                matched
            }
        }?;

        match found {
            Found::EarlyInFlight => {
                if let Some(ref runner) = self.inner.runner {
                    let output = runner.extract_session_output(sid);
                    let mut guard = self.lock_mu();
                    if let Some(in_flight) = guard
                        .dag_in_flight
                        .values_mut()
                        .find(|d| d.session_id.trim() == sid)
                    {
                        in_flight.early_completed_output = Some(output);
                    }
                }
                Some(true)
            }
            Found::RunningStep(run_id, step_idx) => {
                let output = self
                    .inner
                    .runner
                    .as_ref()
                    .map(|r| r.extract_session_output(sid))
                    .unwrap_or_default();
                let trimmed = tail_chars(output.trim(), MAX_PREV_OUTPUT_CHARS);
                self.complete_dag_step_after_session(
                    &run_id,
                    step_idx,
                    sid,
                    trimmed.clone(),
                    trimmed,
                    now_ms,
                );
                Some(true)
            }
            Found::InactiveRunStep(run_id, step_idx) => {
                let output = self
                    .inner
                    .runner
                    .as_ref()
                    .map(|r| r.extract_session_output(sid))
                    .unwrap_or_default();
                let trimmed = tail_chars(output.trim(), MAX_PREV_OUTPUT_CHARS);
                let changed = {
                    let _guard = self.lock_mu();
                    match get_workflow_run(&self.inner.paths, store, &run_id) {
                        Ok(Some(mut run)) => {
                            if let Some(step) = run.steps.get_mut(step_idx)
                                && step.status == WorkflowStepStatus::Running
                                && step.session_id.trim() == sid
                            {
                                step.status = WorkflowStepStatus::Completed;
                                step.output_summary = trimmed;
                                step.error_message.clear();
                                step.finished_at_ms = Some(now_ms);
                                run.updated_at_ms = now_ms;
                                upsert_workflow_run(store, &run).is_ok()
                            } else {
                                false
                            }
                        }
                        _ => false,
                    }
                };
                if changed {
                    self.notify_state_changed();
                }
                Some(changed)
            }
        }
    }

    fn try_handle_dag_session_error(
        &self,
        sid: &str,
        error_msg: &str,
        now_ms: i64,
    ) -> Option<bool> {
        let store = self.inner.settings_store.as_ref()?;
        let found = {
            let mut guard = self.lock_mu();
            if let Some(in_flight) = guard
                .dag_in_flight
                .values_mut()
                .find(|d| d.session_id.trim() == sid)
            {
                in_flight.early_error = Some(error_msg.to_string());
                return Some(true);
            }
            let runs = list_workflow_runs(&self.inner.paths, store).ok()?;
            let mut matched = None;
            for run in runs {
                if !is_dag_run(&run)
                    || !matches!(
                        run.status,
                        WorkflowRunStatus::Running | WorkflowRunStatus::WaitingCheckpoint
                    )
                {
                    continue;
                }
                if let Some((idx, _)) = run.steps.iter().enumerate().find(|(_, st)| {
                    st.status == WorkflowStepStatus::Running && st.session_id.trim() == sid
                }) {
                    matched = Some((run.id, idx));
                    break;
                }
            }
            matched
        }?;

        let err_msg = first_non_empty(&[error_msg.trim(), ERR_MSG_SESSION_ERROR]);
        self.handle_dag_step_failure(
            &found.0,
            found.1,
            classify_failure_reason(&err_msg),
            &err_msg,
            now_ms,
        );
        Some(true)
    }

    fn try_handle_dag_session_stopped(&self, sid: &str, now_ms: i64) -> Option<bool> {
        let store = self.inner.settings_store.as_ref()?;
        let changed = {
            let mut guard = self.lock_mu();
            if let Some(in_flight) = guard
                .dag_in_flight
                .values_mut()
                .find(|d| d.session_id.trim() == sid)
            {
                in_flight.early_stopped = true;
                return Some(true);
            }
            let runs = list_workflow_runs(&self.inner.paths, store).ok()?;
            let mut matched = None;
            for mut run in runs {
                if !is_dag_run(&run) || !run.status.is_active() {
                    continue;
                }
                if let Some((idx, _)) = run.steps.iter().enumerate().find(|(_, st)| {
                    st.status == WorkflowStepStatus::Running && st.session_id.trim() == sid
                }) {
                    run.steps[idx].status = WorkflowStepStatus::Failed;
                    run.steps[idx].error_message = ERR_MSG_MANUAL_STOP.to_string();
                    run.steps[idx].finished_at_ms = Some(now_ms);
                    run.status = WorkflowRunStatus::Paused;
                    run.pause_reason = PAUSE_REASON_MANUAL_STOP.to_string();
                    run.updated_at_ms = now_ms;
                    let _ = upsert_workflow_run(store, &run);
                    self.rebuild_auto_approve_sessions_locked(store);
                    matched = Some(true);
                    break;
                }
            }
            matched
        }?;

        if changed {
            self.notify_state_changed();
        }
        Some(true)
    }
}

const CONFLICT_RESOLVE_MARKER: &str = "ad_conflict_resolve:";

enum DagFailureAction {
    Reschedule,
    Pause {
        stop_sessions: Vec<String>,
        hook_events: Vec<TaskHookEvent>,
        alert: Box<WorkflowPushAlert>,
        abort_integration_path: Option<PathBuf>,
    },
    ContinueAfterPauseDecision {
        hook_events: Vec<TaskHookEvent>,
        abort_integration_path: Option<PathBuf>,
    },
}

enum DagStepLaunch {
    Agent(Box<DagAgentJob>),
    Evaluate {
        run_id: String,
        step_index: usize,
        now_ms: i64,
    },
    RunScript {
        run_id: String,
        step_index: usize,
        now_ms: i64,
    },
}

struct DagAgentJob {
    run_id: String,
    step_index: usize,
    step_id: String,
    seq: u64,
    agent_type: AgentType,
    model: Option<String>,
    hidden_context: Option<String>,
    session_title: Option<String>,
    group_id: Option<String>,
    repo_root: String,
    feature_branch: String,
    worktree_isolated: bool,
    use_integration_cwd: bool,
    existing_wt_path: String,
    existing_wt_branch: String,
    prompt: String,
    attachments: Vec<crate::models::PromptAttachment>,
}

struct DagFinalizingGuard {
    engine: WorkflowEngine,
    key: (String, usize),
}

impl Drop for DagFinalizingGuard {
    fn drop(&mut self) {
        let mut guard = self.engine.lock_mu();
        guard.dag_finalizing.remove(&self.key);
    }
}

pub(crate) fn is_dag_run(run: &WorkflowRun) -> bool {
    let specs: Vec<WorkflowStepSpec> = run.steps.iter().map(|s| s.spec.clone()).collect();
    !is_legacy_sequential(&specs)
}

fn has_active_conflict_resolve(run: &WorkflowRun) -> bool {
    run.steps.iter().any(|step| {
        step.spec
            .hidden_context
            .starts_with(CONFLICT_RESOLVE_MARKER)
            && matches!(
                step.status,
                WorkflowStepStatus::Pending | WorkflowStepStatus::Running
            )
    })
}

fn append_ai_review_report(existing: &str, review: &str) -> String {
    if existing.trim().is_empty() {
        format!("## AI Review\n{review}")
    } else {
        format!("{existing}\n\n## AI Review\n{review}")
    }
}

fn branch_is_ancestor_of_head(integration_path: &Path, branch: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(integration_path)
        .args(["merge-base", "--is-ancestor", branch, "HEAD"])
        .status()
        .is_ok_and(|status| status.success())
}

pub(crate) fn integration_worktree_path(
    workspace_path: &str,
    run_id: &str,
) -> Result<PathBuf, WorkflowError> {
    let run_seg = sanitize_segment(run_id).map_err(|err| WorkflowError::InvalidInput {
        code: "invalid_run_id",
        message: err.to_string(),
    })?;
    Ok(Path::new(workspace_path)
        .join(WORKTREE_DIR_NAME)
        .join(format!("{WORKTREE_PREFIX}{run_seg}-integration")))
}

fn has_unmerged_isolated_ancestor(steps: &[WorkflowStepRun], idx: usize) -> bool {
    let Some(start) = steps.get(idx) else {
        return false;
    };
    if start.spec.kind == WorkflowStepKind::Checkpoint || has_pending_checkpoint_gate(steps, idx) {
        return false;
    }
    let by_id: HashMap<&str, &WorkflowStepRun> =
        steps.iter().map(|s| (s.spec.id.trim(), s)).collect();
    let mut queue: VecDeque<&str> = start.spec.depends_on.iter().map(|d| d.trim()).collect();
    let mut visited = HashSet::new();
    while let Some(dep_id) = queue.pop_front() {
        if dep_id.is_empty() || !visited.insert(dep_id) {
            continue;
        }
        let Some(parent) = by_id.get(dep_id) else {
            continue;
        };
        if parent.spec.worktree_isolated && !parent.merged_into_feature {
            return true;
        }
        if matches!(
            parent.spec.kind,
            WorkflowStepKind::Checkpoint | WorkflowStepKind::UpdateTaskStatus
        ) {
            for grand_dep in &parent.spec.depends_on {
                queue.push_back(grand_dep.trim());
            }
        }
    }
    false
}

fn has_pending_checkpoint_gate(steps: &[WorkflowStepRun], prompt_idx: usize) -> bool {
    let Some(start) = steps.get(prompt_idx) else {
        return false;
    };
    let mut queue = VecDeque::from([start.spec.id.trim()]);
    let mut visited = HashSet::new();
    while let Some(cur_id) = queue.pop_front() {
        if cur_id.is_empty() || !visited.insert(cur_id) {
            continue;
        }
        for step in steps {
            if !step.spec.depends_on.iter().any(|dep| dep.trim() == cur_id) {
                continue;
            }
            match step.spec.kind {
                WorkflowStepKind::Checkpoint => {
                    if matches!(
                        step.status,
                        WorkflowStepStatus::Pending | WorkflowStepStatus::Waiting
                    ) {
                        return true;
                    }
                }
                WorkflowStepKind::UpdateTaskStatus => queue.push_back(step.spec.id.trim()),
                WorkflowStepKind::AgentPrompt
                | WorkflowStepKind::EvaluateResult
                | WorkflowStepKind::RunScript => {}
            }
        }
    }
    false
}

fn checkpoint_gate_approved(steps: &[WorkflowStepRun], prompt_idx: usize) -> bool {
    let Some(start) = steps.get(prompt_idx) else {
        return false;
    };
    let mut queue = VecDeque::from([start.spec.id.trim()]);
    let mut visited = HashSet::new();
    let mut saw_completed_cp = false;
    while let Some(cur_id) = queue.pop_front() {
        if cur_id.is_empty() || !visited.insert(cur_id) {
            continue;
        }
        for step in steps {
            if !step.spec.depends_on.iter().any(|dep| dep.trim() == cur_id) {
                continue;
            }
            match step.spec.kind {
                WorkflowStepKind::Checkpoint => {
                    if step.status == WorkflowStepStatus::Completed {
                        saw_completed_cp = true;
                    } else if matches!(
                        step.status,
                        WorkflowStepStatus::Pending | WorkflowStepStatus::Waiting
                    ) {
                        return false;
                    }
                }
                WorkflowStepKind::UpdateTaskStatus => queue.push_back(step.spec.id.trim()),
                WorkflowStepKind::AgentPrompt
                | WorkflowStepKind::EvaluateResult
                | WorkflowStepKind::RunScript => {}
            }
        }
    }
    saw_completed_cp
}

fn checkpoint_gate_ready_indices(steps: &[WorkflowStepRun]) -> Vec<usize> {
    let by_id: HashMap<&str, (usize, &WorkflowStepRun)> = steps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.spec.id.trim(), (i, s)))
        .collect();
    steps
        .iter()
        .enumerate()
        .filter_map(|(idx, step)| {
            if step.status != WorkflowStepStatus::Pending
                || !matches!(
                    step.spec.kind,
                    WorkflowStepKind::UpdateTaskStatus | WorkflowStepKind::Checkpoint
                )
                || step.spec.depends_on.is_empty()
            {
                return None;
            }
            let mut has_unmerged_isolated_parent = false;
            let all_completed = step.spec.depends_on.iter().all(|raw_dep| {
                let Some(&(p_idx, parent)) = by_id.get(raw_dep.trim()) else {
                    return false;
                };
                if parent.status != WorkflowStepStatus::Completed {
                    return false;
                }
                if parent.spec.worktree_isolated && !parent.merged_into_feature {
                    if !has_pending_checkpoint_gate(steps, p_idx) {
                        return false;
                    }
                    has_unmerged_isolated_parent = true;
                }
                true
            });
            if !all_completed || !has_unmerged_isolated_parent {
                return None;
            }
            let reaches_cp = step.spec.kind == WorkflowStepKind::Checkpoint
                || has_pending_checkpoint_gate(steps, idx);
            reaches_cp.then_some(idx)
        })
        .collect()
}

fn complete_dag_step_locked(
    run: &mut WorkflowRun,
    step_index: usize,
    output_summary: String,
    hook_output_summary: String,
    merged_into_feature: bool,
    now_ms: i64,
) -> TaskHookEvent {
    let task_id = effective_step_task_id(run, step_index);
    if let Some(step) = run.steps.get_mut(step_index) {
        step.status = WorkflowStepStatus::Completed;
        step.output_summary = output_summary;
        step.error_message.clear();
        step.pending_retry_note.clear();
        step.pending_retry_mode = None;
        step.finished_at_ms = Some(now_ms);
        if merged_into_feature {
            step.merged_into_feature = true;
        }
    }
    run.updated_at_ms = now_ms;
    TaskHookEvent::StepCompleted {
        feature_id: run.feature_id.clone(),
        task_id,
        run_id: run.id.clone(),
        is_planning: run.is_feature_planning,
        is_spec_draft: run.is_feature_spec_draft,
        output_summary: hook_output_summary,
        now_ms,
    }
}

fn record_supervisor_event(
    run: &mut WorkflowRun,
    step_id: &str,
    kind: SupervisorEventKind,
    message: &str,
    now_ms: i64,
) {
    run.supervisor_events.push(SupervisorEvent {
        id: super::models::next_step_id(now_ms),
        step_id: step_id.to_string(),
        kind,
        message: message.to_string(),
        created_at_ms: now_ms,
    });
}

fn classify_failure_reason(err_msg: &str) -> FailureReason {
    let lower = err_msg.to_ascii_lowercase();
    if lower.contains("scope violation") || lower.contains("out of scope") {
        FailureReason::ScopeViolation
    } else if lower.contains("quota")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("429")
        || lower.contains("resource_exhausted")
        || lower.contains("overloaded")
    {
        FailureReason::QuotaOrRepeatedFailure
    } else {
        FailureReason::Transient
    }
}

fn run_evaluate_commands(cwd: &Path, commands: &[String]) -> (bool, String, String) {
    let mut sections = Vec::new();
    let mut failed_details = Vec::new();
    let mut all_passed = true;
    let mut ran_any = false;

    for raw in commands {
        let cmd = raw.trim();
        if cmd.is_empty() {
            continue;
        }
        ran_any = true;
        match Command::new("sh")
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
                    let detail = if tail.is_empty() {
                        format!("[FAIL] `{cmd}` (exit {code})")
                    } else {
                        format!("[FAIL] `{cmd}` (exit {code})\n{tail}")
                    };
                    sections.push(detail.clone());
                    failed_details.push(detail);
                }
            }
            Err(err) => {
                all_passed = false;
                let detail = format!("[FAIL] `{cmd}` (spawn error: {err})");
                sections.push(detail.clone());
                failed_details.push(detail);
            }
        }
    }

    if !ran_any {
        sections.push("No evaluate commands configured — shell verification skipped.".to_string());
    }
    (
        all_passed,
        sections.join("\n\n"),
        failed_details.join("\n\n"),
    )
}

fn collect_diff_stat(cwd: &Path, base_branch: &str) -> String {
    let base = base_branch.trim();
    if base.is_empty() {
        return String::new();
    }
    let range = format!("{base}...HEAD");
    Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["diff", "--stat", &range])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Renders a workflow step prompt using single-pass substitution for `{{title}}`,
/// `{{description}}`, `{{prev_output}}` (capped at the trailing 4000 Unicode chars), and
/// `{{checkpoint_note}}`, appending reviewer/retry guidance when applicable.
pub fn render_step_prompt(run: &WorkflowRun, step_index: usize, retry_note: &str) -> String {
    let raw_prompt = run
        .steps
        .get(step_index)
        .map(|s| s.spec.prompt.as_str())
        .unwrap_or("");
    let title = run.input_title.trim();
    let description = run.input_description.trim();
    let prev_raw = resolve_prev_output(run, step_index);
    let prev_output = tail_chars(&prev_raw, MAX_PREV_OUTPUT_CHARS);
    let checkpoint_note = resolve_checkpoint_note(run, step_index);
    let trimmed_cp = checkpoint_note.trim();
    let has_checkpoint_var = raw_prompt.contains("{{checkpoint_note}}");

    let mut rendered = String::with_capacity(raw_prompt.len());
    let mut i = 0usize;
    while i < raw_prompt.len() {
        let rest = &raw_prompt[i..];
        if rest.starts_with("{{title}}") {
            rendered.push_str(title);
            i = i.saturating_add("{{title}}".len());
        } else if rest.starts_with("{{description}}") {
            rendered.push_str(description);
            i = i.saturating_add("{{description}}".len());
        } else if rest.starts_with("{{prev_output}}") {
            rendered.push_str(&prev_output);
            i = i.saturating_add("{{prev_output}}".len());
        } else if rest.starts_with("{{checkpoint_note}}") {
            rendered.push_str(trimmed_cp);
            i = i.saturating_add("{{checkpoint_note}}".len());
        } else if let Some(ch) = rest.chars().next() {
            rendered.push(ch);
            i = i.saturating_add(ch.len_utf8());
        } else {
            break;
        }
    }

    if !trimmed_cp.is_empty() && !has_checkpoint_var {
        rendered.push_str("\n\nAdditional instructions from reviewer:\n");
        rendered.push_str(trimmed_cp);
    }
    let trimmed_retry = retry_note.trim();
    if !trimmed_retry.is_empty() {
        rendered.push_str("\n\nAdditional note from reviewer:\n");
        rendered.push_str(trimmed_retry);
    }
    rendered
}

/// Extracts the latest real assistant response from `live_output`, falling back to `messages`
/// (scanned backwards skipping synthetic tool-only entries), then `summary`, capped at `max_chars`.
pub fn extract_latest_assistant_output_with_limit(
    live_output: Option<&str>,
    messages: &[ChatMessage],
    summary: &str,
    max_chars: usize,
) -> String {
    if let Some(live) = live_output {
        let trimmed = live.trim();
        if !trimmed.is_empty() && !is_tool_only_message_content(trimmed) {
            return tail_chars(trimmed, max_chars);
        }
    }
    for msg in messages.iter().rev() {
        if !msg.role.trim().eq_ignore_ascii_case("assistant") {
            continue;
        }
        let trimmed = msg.content.trim();
        if trimmed.is_empty() || is_tool_only_message_content(trimmed) {
            continue;
        }
        let tool_name = msg.tool_name.trim();
        if !tool_name.is_empty()
            && (trimmed == tool_name || trimmed.starts_with(&format!("{tool_name}:")))
        {
            continue;
        }
        return tail_chars(trimmed, max_chars);
    }
    let trimmed_summary = summary.trim();
    if trimmed_summary.is_empty() || is_tool_only_message_content(trimmed_summary) {
        String::new()
    } else {
        tail_chars(trimmed_summary, max_chars)
    }
}

/// Extracts the latest real assistant response from `live_output`, falling back to `messages`
/// (scanned backwards skipping synthetic tool-only entries), then `summary`, capped at 4000 chars.
pub fn extract_latest_assistant_output(
    live_output: Option<&str>,
    messages: &[ChatMessage],
    summary: &str,
) -> String {
    extract_latest_assistant_output_with_limit(
        live_output,
        messages,
        summary,
        MAX_PREV_OUTPUT_CHARS,
    )
}

/// Reports whether `content` is a synthetic tool activity status line rather than assistant prose.
pub fn is_tool_only_message_content(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.starts_with("Running command:")
        || trimmed.starts_with("Tool:")
        || trimmed.starts_with("Running:")
        || trimmed == "Running command..."
        || trimmed.starts_with("Searching web:")
        || trimmed == "Searching web..."
        || trimmed.starts_with("Calling subagent:")
        || trimmed == "Calling subagent..."
        || trimmed.starts_with("Running workflow:")
        || trimmed == "Running workflow..."
        || trimmed == "Coordinating swarm..."
        || trimmed == "Waiting for answer"
        || trimmed.starts_with("Chạy lệnh:")
        || trimmed.starts_with("Công cụ:")
        || trimmed.starts_with("Đang chạy:")
        || trimmed == "Đang chạy lệnh..."
        || trimmed.starts_with("Đang tìm web:")
        || trimmed == "Đang tìm web..."
        || trimmed.starts_with("Đang gọi subagent:")
        || trimmed == "Đang gọi subagent..."
        || trimmed.starts_with("Đang chạy workflow:")
        || trimmed == "Đang chạy workflow..."
        || trimmed == "Đang điều phối swarm..."
        || trimmed == "Đang chờ trả lời"
}

/// Wraps `prompt` with `hidden_context` using the single handoff block convention when non-empty.
pub fn build_dispatched_prompt(hidden_context: Option<&str>, prompt: &str) -> Option<String> {
    let trimmed = hidden_context.map(str::trim).filter(|s| !s.is_empty())?;
    Some(prepend_hidden_context(trimmed, prompt))
}

/// Returns the lowest step index eligible for live step editing on `run`.
pub fn find_editable_step_start_index(run: &WorkflowRun) -> usize {
    if run.waiting_current_turn || run.current_step_index < 0 {
        return 0;
    }
    let cur = run.current_step_index as usize;
    if cur >= run.steps.len() {
        return run.steps.len();
    }
    let step = &run.steps[cur];
    if matches!(
        step.status,
        WorkflowStepStatus::Pending | WorkflowStepStatus::Failed
    ) || (step.status == WorkflowStepStatus::Waiting
        && !run.waiting_target_session_id.trim().is_empty())
    {
        return cur;
    }
    cur.saturating_add(1).min(run.steps.len())
}

struct ValidatedTemplateFields {
    name: String,
    description: String,
    default_project_name: String,
    default_agent: Option<AgentType>,
    steps: Vec<WorkflowStepSpec>,
}

fn validate_template_input(
    input: &TemplateInput,
) -> Result<ValidatedTemplateFields, WorkflowError> {
    if input.name.contains('\0')
        || input.description.contains('\0')
        || input.default_project_name.contains('\0')
    {
        return Err(WorkflowError::InvalidInput {
            code: "invalid_template",
            message: "Template fields cannot contain NUL bytes".to_string(),
        });
    }
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err(WorkflowError::InvalidInput {
            code: "invalid_template_name",
            message: "Template name is required".to_string(),
        });
    }
    if name.chars().count() > MAX_WORKFLOW_NAME_CHARS {
        return Err(WorkflowError::InvalidInput {
            code: "invalid_template_name",
            message: format!("Template name must be at most {MAX_WORKFLOW_NAME_CHARS} characters"),
        });
    }
    let steps = validate_workflow_step_specs(&input.steps, false, true, false)?;
    Ok(ValidatedTemplateFields {
        name,
        description: input.description.trim().to_string(),
        default_project_name: input.default_project_name.trim().to_string(),
        default_agent: input.default_agent.clone(),
        steps,
    })
}

fn resolve_prev_output(run: &WorkflowRun, step_index: usize) -> String {
    if let Some(step) = run.steps.get(step_index)
        && !step.spec.depends_on.is_empty()
    {
        let mut by_id: HashMap<&str, &WorkflowStepRun> = HashMap::with_capacity(run.steps.len());
        for st in &run.steps {
            by_id.insert(st.spec.id.trim(), st);
        }
        let mut queue: VecDeque<&str> = step
            .spec
            .depends_on
            .iter()
            .map(|d| d.trim())
            .filter(|d| !d.is_empty())
            .collect();
        let mut visited: HashSet<&str> = HashSet::new();
        let mut collected: Vec<String> = Vec::new();
        while let Some(dep_id) = queue.pop_front() {
            if !visited.insert(dep_id) {
                continue;
            }
            let Some(parent) = by_id.get(dep_id).copied() else {
                continue;
            };
            if parent.spec.kind == WorkflowStepKind::AgentPrompt {
                let summary = parent.output_summary.trim();
                if parent.status == WorkflowStepStatus::Completed && !summary.is_empty() {
                    let label = first_non_empty(&[parent.spec.title.trim(), parent.spec.id.trim()]);
                    collected.push(format!("## {label}\n{summary}"));
                }
            } else {
                for grand_dep in &parent.spec.depends_on {
                    let trimmed = grand_dep.trim();
                    if !trimmed.is_empty() {
                        queue.push_back(trimmed);
                    }
                }
            }
        }
        if !collected.is_empty() {
            return collected.join("\n\n");
        }
        return run.initial_output.clone();
    }
    let limit = step_index.min(run.steps.len());
    for st in run.steps[..limit].iter().rev() {
        if st.spec.kind == WorkflowStepKind::AgentPrompt
            && st.status == WorkflowStepStatus::Completed
        {
            return st.output_summary.clone();
        }
    }
    run.initial_output.clone()
}

fn resolve_checkpoint_note(run: &WorkflowRun, step_index: usize) -> String {
    let limit = step_index.min(run.steps.len());
    let mut collected = Vec::new();
    for st in run.steps[..limit].iter().rev() {
        if st.spec.kind == WorkflowStepKind::AgentPrompt {
            break;
        }
        if st.spec.kind == WorkflowStepKind::Checkpoint
            && st.status == WorkflowStepStatus::Completed
        {
            let trimmed = st.note.trim();
            if !trimmed.is_empty() {
                collected.push(trimmed);
            }
        }
    }
    collected.reverse();
    collected.join("\n\n")
}

fn ensure_session_attachable(sess: &WorkflowSessionRef) -> Result<(), WorkflowError> {
    if sess.has_queued_prompts {
        return Err(WorkflowError::Conflict {
            code: "session_has_queue",
            message: format!("Session '{}' has queued prompts", sess.id),
        });
    }
    if sess.is_external_busy {
        return Err(WorkflowError::Conflict {
            code: "session_active",
            message: format!(
                "Session '{}' is currently active in Antigravity IDE",
                sess.id
            ),
        });
    }
    Ok(())
}

fn active_run_owns_session(run: &WorkflowRun, sid: &str) -> bool {
    run.current_session_id.trim() == sid
        || run.attached_session_id.trim() == sid
        || run.waiting_target_session_id.trim() == sid
        || run.session_ids.iter().any(|s| s.trim() == sid)
}

pub(crate) fn workflow_run_references_session(run: &WorkflowRun, sid: &str) -> bool {
    if run.current_session_id.trim() == sid
        || run.waiting_target_session_id.trim() == sid
        || run.attached_session_id.trim() == sid
        || run.parent_session_id.trim() == sid
    {
        return true;
    }
    if run.session_ids.iter().any(|id| id.trim() == sid) {
        return true;
    }
    run.steps
        .iter()
        .any(|st| st.session_id.trim() == sid || st.spec.target_session_id.trim() == sid)
}

fn run_actively_listens_to_session_locked(
    guard: &EngineState,
    run: &WorkflowRun,
    session_id: &str,
) -> bool {
    if guard
        .in_flight_dispatch
        .get(&run.id)
        .is_some_and(|d| d.session_id.trim() == session_id)
    {
        return true;
    }
    if run.waiting_current_turn && run.current_session_id.trim() == session_id {
        return true;
    }
    !run.waiting_current_turn
        && run.waiting_target_session_id.trim().is_empty()
        && valid_step_index(run).is_some_and(|idx| {
            let active = &run.steps[idx];
            active.status == WorkflowStepStatus::Running && active.session_id.trim() == session_id
        })
}

fn has_pending_new_session_dispatch(guard: &EngineState) -> bool {
    guard
        .in_flight_dispatch
        .values()
        .chain(guard.dag_in_flight.values())
        .any(|d| d.session_id.trim().is_empty())
}

fn has_pending_new_session_planning_dispatch(guard: &EngineState) -> bool {
    guard
        .in_flight_dispatch
        .values()
        .chain(guard.dag_in_flight.values())
        .any(|d| d.is_feature_planning && d.session_id.trim().is_empty())
}

fn prune_early_unmatched_locked(guard: &mut EngineState) {
    let now = Instant::now();
    guard
        .early_unmatched_events
        .retain(|_, (ts, _)| now.saturating_duration_since(*ts) <= EARLY_UNMATCHED_EVENT_TTL);
}

fn prune_recent_sync_completed_locked(guard: &mut EngineState, now: Instant) {
    guard
        .recent_sync_completed
        .retain(|_, ts| now.saturating_duration_since(*ts) <= RECENT_SYNC_COMPLETED_TTL);
}

fn record_recent_sync_completed_locked(guard: &mut EngineState, sid: &str) {
    let trimmed = sid.trim();
    if trimmed.is_empty() {
        return;
    }
    let now = Instant::now();
    prune_recent_sync_completed_locked(guard, now);
    guard.recent_sync_completed.insert(trimmed.to_string(), now);
}

fn consume_recent_sync_completed_locked(guard: &mut EngineState, sid: &str) -> bool {
    if guard.recent_sync_completed.is_empty() {
        return false;
    }
    let now = Instant::now();
    prune_recent_sync_completed_locked(guard, now);
    guard.recent_sync_completed.remove(sid.trim()).is_some()
}

pub(crate) fn effective_step_task_id(run: &WorkflowRun, step_index: usize) -> String {
    run.steps
        .get(step_index)
        .map(|s| s.spec.task_id.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| run.task_id.trim())
        .to_string()
}

pub(crate) fn run_terminal_hook_event(run: &WorkflowRun, now_ms: i64) -> TaskHookEvent {
    TaskHookEvent::RunTerminal {
        feature_id: run.feature_id.clone(),
        run_id: run.id.clone(),
        is_planning: run.is_feature_planning,
        is_spec_draft: run.is_feature_spec_draft,
        status: run.status,
        now_ms,
    }
}

fn push_step_started_hook_events(
    eff: &mut AdvanceEffects,
    run: &WorkflowRun,
    step_index: usize,
    mode: DispatchMode,
    session_id: &str,
    now_ms: i64,
) {
    if run.is_feature_spec_draft {
        return;
    }
    let task_id = effective_step_task_id(run, step_index);
    eff.hook_events.push(TaskHookEvent::StepStarted {
        feature_id: run.feature_id.clone(),
        task_id: task_id.clone(),
        run_id: run.id.clone(),
        now_ms,
    });
    if mode == DispatchMode::Continue && !session_id.trim().is_empty() {
        eff.hook_events.push(TaskHookEvent::StepSessionLinked {
            feature_id: run.feature_id.clone(),
            task_id,
            run_id: run.id.clone(),
            is_planning: run.is_feature_planning,
            session_id: session_id.trim().to_string(),
            now_ms,
        });
    }
}

pub(crate) fn complete_step_with_hook_output_locked(
    run: &mut WorkflowRun,
    step_index: usize,
    output_summary: String,
    hook_output_summary: String,
    now_ms: i64,
) -> TaskHookEvent {
    let task_id = effective_step_task_id(run, step_index);
    let mut final_output = output_summary;
    if let Some(step) = run.steps.get_mut(step_index) {
        if step.spec.kind == WorkflowStepKind::EvaluateResult && !step.session_id.trim().is_empty()
        {
            let combined = append_ai_review_report(&run.evaluation_report, &final_output);
            run.evaluation_report = combined.clone();
            final_output = combined;
        }
        step.status = WorkflowStepStatus::Completed;
        step.output_summary = final_output;
        step.error_message.clear();
        step.pending_retry_note.clear();
        step.pending_retry_mode = None;
        step.finished_at_ms = Some(now_ms);
    }
    run.current_step_index = isize::try_from(step_index.saturating_add(1)).unwrap_or(isize::MAX);
    run.updated_at_ms = now_ms;
    TaskHookEvent::StepCompleted {
        feature_id: run.feature_id.clone(),
        task_id,
        run_id: run.id.clone(),
        is_planning: run.is_feature_planning,
        is_spec_draft: run.is_feature_spec_draft,
        output_summary: hook_output_summary,
        now_ms,
    }
}

pub(crate) fn fail_step_and_run_locked(
    run: &mut WorkflowRun,
    step_index: usize,
    err_msg: &str,
    now_ms: i64,
) -> (WorkflowPushAlert, [TaskHookEvent; 2]) {
    let msg = first_non_empty(&[err_msg, ERR_MSG_SESSION_ERROR]);
    let task_id = effective_step_task_id(run, step_index);
    if let Some(step) = run.steps.get_mut(step_index) {
        step.status = WorkflowStepStatus::Failed;
        step.error_message = msg.clone();
        step.finished_at_ms = Some(now_ms);
    }
    run.status = WorkflowRunStatus::Failed;
    run.pause_reason.clear();
    run.error_message = msg.clone();
    run.updated_at_ms = now_ms;
    let alert = build_error_push_alert(run, &msg);
    let events = [
        TaskHookEvent::StepFailed {
            feature_id: run.feature_id.clone(),
            task_id,
            run_id: run.id.clone(),
            is_planning: run.is_feature_planning,
            is_spec_draft: run.is_feature_spec_draft,
            error_message: msg,
            now_ms,
        },
        run_terminal_hook_event(run, now_ms),
    ];
    (alert, events)
}

fn park_waiting_target_session_locked(
    store: &SettingsStore,
    run: &mut WorkflowRun,
    step_index: usize,
    target_session_id: &str,
    note: &str,
    now_ms: i64,
) -> Result<(), WorkflowError> {
    run.waiting_target_session_id = target_session_id.to_string();
    if let Some(step) = run.steps.get_mut(step_index) {
        step.status = WorkflowStepStatus::Waiting;
        if step.started_at_ms.is_none() {
            step.started_at_ms = Some(now_ms);
        }
        step.finished_at_ms = None;
        step.error_message.clear();
        step.note = note.to_string();
    }
    run.pause_reason.clear();
    run.error_message.clear();
    run.updated_at_ms = now_ms;
    upsert_workflow_run(store, run)
}

pub(crate) fn validate_existing_step_guards_from_cache(
    cache: &RunnerSessionCache,
    specs: &[WorkflowStepSpec],
) -> Result<(), WorkflowError> {
    for sp in specs {
        if sp.kind != WorkflowStepKind::AgentPrompt
            || sp.session_mode != Some(WorkflowSessionMode::Existing)
        {
            continue;
        }
        let target_id = sp.target_session_id.trim();
        if let Some(sess) = cache.get_session(target_id) {
            ensure_session_attachable(&sess)?;
        }
    }
    Ok(())
}

fn extract_output_from_cache_with_limit(
    raw_opt: Option<&str>,
    fallback_summary: &str,
    max_chars: usize,
) -> String {
    if let Some(raw) = raw_opt {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !is_tool_only_message_content(trimmed) {
            return tail_chars(trimmed, max_chars);
        }
    }
    let trimmed_fallback = fallback_summary.trim();
    if trimmed_fallback.is_empty() || is_tool_only_message_content(trimmed_fallback) {
        String::new()
    } else {
        tail_chars(trimmed_fallback, max_chars)
    }
}

pub(crate) fn extract_output_from_cache(
    cache: &RunnerSessionCache,
    session_id: &str,
    fallback_summary: &str,
) -> String {
    let sid = session_id.trim();
    let raw_opt = (!sid.is_empty())
        .then(|| cache.get_entry(sid).and_then(|e| e.output.as_deref()))
        .flatten();
    extract_output_from_cache_with_limit(raw_opt, fallback_summary, MAX_PREV_OUTPUT_CHARS)
}

pub(crate) fn extract_raw_output_from_cache(
    cache: &RunnerSessionCache,
    session_id: &str,
    fallback_summary: &str,
) -> String {
    let sid = session_id.trim();
    let raw_opt = (!sid.is_empty())
        .then(|| {
            cache
                .get_entry(sid)
                .and_then(|e| e.raw_output.as_deref().or(e.output.as_deref()))
        })
        .flatten();
    extract_output_from_cache_with_limit(raw_opt, fallback_summary, MAX_PLANNING_OUTPUT_CHARS)
}

pub(crate) fn extract_step_outputs_from_cache(
    cache: &RunnerSessionCache,
    run: &WorkflowRun,
    session_id: &str,
    fallback_summary: &str,
) -> (String, String) {
    let capped = extract_output_from_cache(cache, session_id, fallback_summary);
    let hook_output = if run.is_feature_planning || run.is_feature_spec_draft {
        extract_raw_output_from_cache(cache, session_id, fallback_summary)
    } else {
        capped.clone()
    };
    (capped, hook_output)
}

fn resolve_step_completion_outputs(
    in_flight: &InFlightDispatch,
    cache: &RunnerSessionCache,
    run: &WorkflowRun,
    session_id: &str,
    sess_opt: Option<&WorkflowSessionRef>,
) -> (String, String) {
    let fallback = sess_opt
        .map(|s| s.summary.clone())
        .unwrap_or_else(|| cache.session_summary(session_id));
    if in_flight.early_completed
        && let Some(ref output) = in_flight.early_completed_output
    {
        let capped = output.clone();
        let hook_output = if run.is_feature_planning || run.is_feature_spec_draft {
            in_flight
                .early_completed_raw_output
                .clone()
                .unwrap_or_else(|| extract_raw_output_from_cache(cache, session_id, &fallback))
        } else {
            capped.clone()
        };
        return (capped, hook_output);
    }
    extract_step_outputs_from_cache(cache, run, session_id, &fallback)
}

fn resolve_agent_step_target_from_cache(
    cache: &RunnerSessionCache,
    run: &WorkflowRun,
    step: &WorkflowStepRun,
) -> TargetResolveOutcome {
    if step.pending_retry_mode == Some(WorkflowRetrySessionMode::Reuse)
        && !step.session_id.trim().is_empty()
    {
        let target_id = step.session_id.trim();
        let Some(entry) = cache.get_entry(target_id) else {
            return TargetResolveOutcome::NeedSessionInfo(vec![target_id.to_string()]);
        };
        if let Some(ref target_sess) = entry.session {
            let effective_agent = step.spec.agent_type.as_ref().unwrap_or(&run.default_agent);
            if target_sess.agent_type == *effective_agent
                && (same_workspace_path(&target_sess.workspace_path, &run.workspace_path)
                    || prev_step_targeted_session(run, &target_sess.id)
                    || (step.spec.session_mode == Some(WorkflowSessionMode::Existing)
                        && step.spec.target_session_id.trim() == target_sess.id))
            {
                return TargetResolveOutcome::Resolved {
                    mode: DispatchMode::Continue,
                    session_id: target_sess.id.clone(),
                };
            }
        }
        return TargetResolveOutcome::Resolved {
            mode: if step.spec.session_mode == Some(WorkflowSessionMode::NewSub) {
                DispatchMode::NewSub
            } else {
                DispatchMode::New
            },
            session_id: String::new(),
        };
    }

    if step.pending_retry_mode == Some(WorkflowRetrySessionMode::New) {
        return TargetResolveOutcome::Resolved {
            mode: if step.spec.session_mode == Some(WorkflowSessionMode::NewSub) {
                DispatchMode::NewSub
            } else {
                DispatchMode::New
            },
            session_id: String::new(),
        };
    }

    let raw_mode = step
        .spec
        .session_mode
        .unwrap_or(WorkflowSessionMode::Continue);
    match raw_mode {
        WorkflowSessionMode::Continue => {
            let cur_sid = run.current_session_id.trim();
            if cur_sid.is_empty() {
                return TargetResolveOutcome::Resolved {
                    mode: DispatchMode::New,
                    session_id: String::new(),
                };
            }
            let Some(entry) = cache.get_entry(cur_sid) else {
                return TargetResolveOutcome::NeedSessionInfo(vec![cur_sid.to_string()]);
            };
            let Some(ref cur_sess) = entry.session else {
                return TargetResolveOutcome::Resolved {
                    mode: DispatchMode::New,
                    session_id: String::new(),
                };
            };
            if !same_workspace_path(&cur_sess.workspace_path, &run.workspace_path)
                && !prev_step_targeted_session(run, &cur_sess.id)
            {
                return TargetResolveOutcome::Resolved {
                    mode: DispatchMode::New,
                    session_id: String::new(),
                };
            }
            TargetResolveOutcome::Resolved {
                mode: DispatchMode::Continue,
                session_id: cur_sess.id.clone(),
            }
        }
        WorkflowSessionMode::New => TargetResolveOutcome::Resolved {
            mode: DispatchMode::New,
            session_id: String::new(),
        },
        WorkflowSessionMode::NewSub => TargetResolveOutcome::Resolved {
            mode: DispatchMode::NewSub,
            session_id: String::new(),
        },
        WorkflowSessionMode::Existing => TargetResolveOutcome::Resolved {
            mode: DispatchMode::New,
            session_id: String::new(),
        },
    }
}

fn prev_step_targeted_session(run: &WorkflowRun, session_id: &str) -> bool {
    let sid = session_id.trim();
    if sid.is_empty() || run.current_step_index <= 0 {
        return false;
    }
    let limit = (run.current_step_index as usize).min(run.steps.len());
    for st in run.steps[..limit].iter().rev() {
        if st.spec.kind != WorkflowStepKind::AgentPrompt
            || st.status != WorkflowStepStatus::Completed
        {
            continue;
        }
        if st.session_id.trim() != sid {
            return false;
        }
        if st.spec.session_mode == Some(WorkflowSessionMode::Existing) {
            return true;
        }
    }
    false
}

fn resolve_new_session_parent_from_cache(
    cache: &RunnerSessionCache,
    run: &WorkflowRun,
    step_index: usize,
    mode: DispatchMode,
) -> Result<Option<String>, Vec<String>> {
    let mut candidates = Vec::new();
    let explicit_parent = run.parent_session_id.trim();
    if !explicit_parent.is_empty() {
        candidates.push(explicit_parent.to_string());
    } else if mode == DispatchMode::NewSub {
        let limit = step_index.min(run.steps.len());
        for st in run.steps[..limit].iter().rev() {
            append_unique_string(&mut candidates, &st.session_id);
        }
        append_unique_string(&mut candidates, &run.attached_session_id);
        if step_index > 0
            && let Some(first_sid) = run.session_ids.first()
        {
            append_unique_string(&mut candidates, first_sid);
        }
    }

    for cand in candidates {
        if let Some(root_id) = resolve_root_from_cache(cache, &cand)?
            && !root_id.is_empty()
        {
            return Ok(Some(root_id));
        }
    }
    Ok(None)
}

fn resolve_root_from_cache(
    cache: &RunnerSessionCache,
    raw_session_id: &str,
) -> Result<Option<String>, Vec<String>> {
    let start = raw_session_id.trim();
    if start.is_empty() {
        return Ok(None);
    }
    let mut sessions = Vec::new();
    let mut visited = HashSet::new();
    let mut cur = start.to_string();

    for _ in 0..32 {
        if !visited.insert(cur.clone()) {
            break;
        }
        let Some(entry) = cache.get_entry(&cur) else {
            if cache.has_runner {
                return Err(vec![cur]);
            }
            break;
        };
        let Some(ref sess_ref) = entry.session else {
            break;
        };
        let next_parent = sess_ref.parent_session_id.trim().to_string();
        sessions.push(Session {
            id: sess_ref.id.clone(),
            parent_session_id: next_parent.clone(),
            ..Session::default()
        });
        if next_parent.is_empty() {
            break;
        }
        cur = next_parent;
    }

    Ok(resolve_root_session_id(&sessions, start))
}

fn build_new_session_title(run: &WorkflowRun, step_title: &str) -> Option<String> {
    let base = {
        let st = run.session_title.trim();
        if !st.is_empty() { st } else { run.name.trim() }
    };
    if base.is_empty() {
        return None;
    }
    let clean_step = step_title.trim();
    let combined = if clean_step.is_empty() {
        base.to_string()
    } else {
        format!("{base} — {clean_step}")
    };
    let capped = truncate_chars(&combined, MAX_WORKFLOW_SESSION_TITLE_CHARS);
    let trimmed = capped.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub(crate) fn valid_step_index(run: &WorkflowRun) -> Option<usize> {
    if run.current_step_index < 0 {
        return None;
    }
    let idx = run.current_step_index as usize;
    (idx < run.steps.len()).then_some(idx)
}

pub(crate) fn same_workspace_path(a: &str, b: &str) -> bool {
    let ca = clean_unix_path(a);
    let cb = clean_unix_path(b);
    ca.is_empty() || cb.is_empty() || ca == cb
}

pub(crate) fn append_unique_string(list: &mut Vec<String>, item: &str) {
    let trimmed = item.trim();
    if trimmed.is_empty() || list.iter().any(|s| s == trimmed) {
        return;
    }
    list.push(trimmed.to_string());
}

fn first_non_empty(values: &[&str]) -> String {
    for v in values {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    String::new()
}

fn project_label(project_name: &str) -> String {
    let trimmed = project_name.trim();
    if trimmed.is_empty() {
        "Workspace".to_string()
    } else {
        trimmed.to_string()
    }
}

fn encode_uri_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        let is_unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn workflow_target_url(session_id: &str, run_id: &str) -> String {
    let sid = session_id.trim();
    if !sid.is_empty() {
        return format!("/#/session/{}", encode_uri_component(sid));
    }
    format!(
        "/#/workflows?tab=runs&run={}",
        encode_uri_component(run_id.trim())
    )
}

fn workflow_target_url_for_run(run: &WorkflowRun) -> String {
    let feature_id = run.feature_id.trim();
    if !feature_id.is_empty() {
        return format!("/#/features?feature={}", encode_uri_component(feature_id));
    }
    workflow_target_url(&run.current_session_id, &run.id)
}

fn build_checkpoint_push_alert(run: &WorkflowRun, step_idx: usize) -> WorkflowPushAlert {
    let step = &run.steps[step_idx];
    let step_label = {
        let trimmed = step.spec.title.trim();
        if trimmed.is_empty() {
            format!("Step {}", step_idx.saturating_add(1))
        } else {
            trimmed.to_string()
        }
    };
    WorkflowPushAlert {
        kind: "warn".to_string(),
        tag: format!("wf-cp-{}-{}", run.id, step.spec.id),
        title: format!(
            "⏸️ Workflow awaiting approval • 📁 {}",
            project_label(&run.project_name)
        ),
        body: format!("{} — {}", run.name, step_label),
        url: workflow_target_url_for_run(run),
        session_id: run.current_session_id.clone(),
        alert_kind: WorkflowPushAlertKind::Checkpoint,
        run_id: run.id.clone(),
        feature_id: run.feature_id.clone(),
        project_name: run.project_name.clone(),
        workflow_name: run.name.clone(),
    }
}

fn build_completed_push_alert(run: &WorkflowRun) -> WorkflowPushAlert {
    WorkflowPushAlert {
        kind: "done".to_string(),
        tag: format!("wf-done-{}", run.id),
        title: format!(
            "✅ Workflow completed • 📁 {}",
            project_label(&run.project_name)
        ),
        body: run.name.clone(),
        url: workflow_target_url_for_run(run),
        session_id: run.current_session_id.clone(),
        alert_kind: WorkflowPushAlertKind::Completed,
        run_id: run.id.clone(),
        feature_id: run.feature_id.clone(),
        project_name: run.project_name.clone(),
        workflow_name: run.name.clone(),
    }
}

fn build_error_push_alert(run: &WorkflowRun, err_msg: &str) -> WorkflowPushAlert {
    let body = {
        let trimmed = err_msg.trim();
        if trimmed.is_empty() {
            run.name.clone()
        } else {
            format!("{} — {}", run.name, trimmed)
        }
    };
    WorkflowPushAlert {
        kind: "error".to_string(),
        tag: format!("wf-err-{}", run.id),
        title: format!(
            "❌ Workflow failed • 📁 {}",
            project_label(&run.project_name)
        ),
        body,
        url: workflow_target_url_for_run(run),
        session_id: run.current_session_id.clone(),
        alert_kind: WorkflowPushAlertKind::Error,
        run_id: run.id.clone(),
        feature_id: run.feature_id.clone(),
        project_name: run.project_name.clone(),
        workflow_name: run.name.clone(),
    }
}

pub(crate) fn build_pause_push_alert(run: &WorkflowRun) -> WorkflowPushAlert {
    let body = {
        let trimmed = run.pause_reason.trim();
        if trimmed.is_empty() {
            run.name.clone()
        } else {
            format!("{} — {}", run.name, trimmed)
        }
    };
    WorkflowPushAlert {
        kind: "warn".to_string(),
        tag: format!("wf-pause-{}", run.id),
        title: format!(
            "⚠️ Workflow paused • 📁 {}",
            project_label(&run.project_name)
        ),
        body,
        url: workflow_target_url_for_run(run),
        session_id: run.current_session_id.clone(),
        alert_kind: WorkflowPushAlertKind::Paused,
        run_id: run.id.clone(),
        feature_id: run.feature_id.clone(),
        project_name: run.project_name.clone(),
        workflow_name: run.name.clone(),
    }
}

pub(crate) fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(1_700_000_000_000)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use rusqlite::{Connection, params};

    use super::*;
    use crate::models::{AgentType, ChatMessage, SessionStatus};
    use crate::settings_store::SettingsStore;
    use crate::workflow::controls::{
        CancelRunInput, CheckpointDecisionAction, CheckpointDecisionInput, ResumeRunAction,
        ResumeRunInput, UpdateRunProjectInput,
    };
    use crate::workflow::models::{
        MAX_PREV_OUTPUT_CHARS, MAX_WORKFLOW_SESSION_TITLE_CHARS, WorkflowRetrySessionMode,
        WorkflowRun, WorkflowRunStatus, WorkflowSessionMode, WorkflowStepKind, WorkflowStepRun,
        WorkflowStepSpec, WorkflowStepStatus,
    };
    use crate::workflow::store::{BUCKET_WORKFLOW_RUN, upsert_workflow_run};
    use crate::workspace::WorkspacePaths;

    const BASE_TS: i64 = 1_700_000_000_000;
    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TestEnv {
        dir: PathBuf,
        paths: WorkspacePaths,
        store: Arc<SettingsStore>,
    }

    impl TestEnv {
        fn new(label: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-wf-engine-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let hub_db = dir.join("hub.db");
            let state_db = dir.join("state.db");
            let conn = Connection::open(&hub_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE kv_records (
                    bucket TEXT NOT NULL,
                    id TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    updated_at TEXT NOT NULL DEFAULT '',
                    PRIMARY KEY (bucket, id)
                );",
            )
            .unwrap();
            drop(conn);
            let store = Arc::new(SettingsStore::open(state_db).unwrap());
            let paths = WorkspacePaths {
                hub_db,
                antigravity_summaries_db: dir.join("summaries.db"),
                antigravity_brain_dir: dir.join("brain"),
            };
            Self { dir, paths, store }
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[derive(Debug, Clone)]
    struct RecordedStartCall {
        agent_type: AgentType,
        workspace_path: String,
        prompt: String,
        model: Option<String>,
        hidden_context: Option<String>,
        session_title: Option<String>,
        parent_session_id: Option<String>,
        group_id: Option<String>,
        attachments: Vec<crate::models::PromptAttachment>,
        workflow_run_id: String,
        created_session_id: String,
    }

    #[derive(Debug, Clone)]
    struct RecordedSendCall {
        session_id: String,
        workspace_path: String,
        prompt: String,
        model: Option<String>,
        hidden_context: Option<String>,
        attachments: Vec<crate::models::PromptAttachment>,
        workflow_run_id: String,
    }

    type StartHook = Box<dyn Fn(&str, &WorkflowEngine) + Send + Sync>;
    type SendHook = Box<dyn Fn(&str, &WorkflowEngine) + Send + Sync>;
    type ExtractHook = Box<dyn Fn(&str, &WorkflowEngine) + Send + Sync>;
    type StopHook = Box<dyn Fn(&str) + Send + Sync>;

    #[derive(Default)]
    struct FakeRunnerState {
        sessions: HashMap<String, WorkflowSessionRef>,
        outputs: HashMap<String, String>,
        busy_overrides: HashMap<String, bool>,
        next_seq: u64,
        start_calls: Vec<RecordedStartCall>,
        send_calls: Vec<RecordedSendCall>,
        stop_calls: Vec<String>,
        start_errors: VecDeque<WorkflowError>,
        send_errors: VecDeque<WorkflowError>,
        on_start_hook: Option<StartHook>,
        on_send_hook: Option<SendHook>,
        on_post_extract_hook: Option<ExtractHook>,
        on_stop_hook: Option<StopHook>,
        engine_slot: Option<WorkflowEngine>,
        reentrant_probe: bool,
        reentrant_probe_calls: usize,
        /// When true, `validate_and_normalize_step_attachments` performs real
        /// workspace/upload resolution like `ServerWorkflowRunner` does.
        resolve_step_attachments: bool,
        /// `(workspace_path, allowed_workflow_run_id)` observed by validation.
        attachment_validate_calls: Vec<(String, Option<String>)>,
    }

    #[derive(Clone, Default)]
    struct FakeRunner {
        inner: Arc<Mutex<FakeRunnerState>>,
    }

    impl FakeRunner {
        fn new() -> Self {
            Self {
                inner: Arc::new(Mutex::new(FakeRunnerState {
                    next_seq: 1,
                    ..Default::default()
                })),
            }
        }

        fn insert_session(&self, sess: WorkflowSessionRef) {
            let mut g = self.inner.lock().unwrap();
            if !sess.summary.is_empty() {
                g.outputs
                    .entry(sess.id.clone())
                    .or_insert_with(|| sess.summary.clone());
            }
            g.sessions.insert(sess.id.clone(), sess);
        }

        fn set_session_idle(&self, session_id: &str, output: &str) {
            let mut g = self.inner.lock().unwrap();
            if let Some(s) = g.sessions.get_mut(session_id) {
                s.status = SessionStatus::Idle;
                s.is_local_busy = false;
                s.summary = output.to_string();
            }
            g.outputs.insert(session_id.to_string(), output.to_string());
        }

        fn set_local_busy(&self, session_id: &str, busy: bool) {
            let mut g = self.inner.lock().unwrap();
            if let Some(s) = g.sessions.get_mut(session_id) {
                s.is_local_busy = busy;
            }
        }

        fn set_session_error(&self, session_id: &str, err: &str) {
            let mut g = self.inner.lock().unwrap();
            if let Some(s) = g.sessions.get_mut(session_id) {
                s.status = SessionStatus::Error;
                s.is_local_busy = false;
                s.summary = err.to_string();
            }
        }

        fn set_engine(&self, engine: WorkflowEngine) {
            self.inner.lock().unwrap().engine_slot = Some(engine);
        }

        fn enable_reentrant_probe(&self) {
            self.inner.lock().unwrap().reentrant_probe = true;
        }

        fn reentrant_probe_calls(&self) -> usize {
            self.inner.lock().unwrap().reentrant_probe_calls
        }

        fn maybe_probe(&self, sid: &str) {
            let (enabled, engine_opt) = {
                let g = self.inner.lock().unwrap();
                (g.reentrant_probe, g.engine_slot.clone())
            };
            if enabled && let Some(eng) = engine_opt {
                let _ = eng.is_session_locked_by_running_step(sid);
                let _ = eng.has_active_run_for_session(sid);
                let _ = eng.auto_approve_session_snapshot();
                let _ = eng.list_runs(None, None, None);
                self.inner.lock().unwrap().reentrant_probe_calls += 1;
            }
        }

        fn set_on_start_hook(&self, hook: StartHook) {
            self.inner.lock().unwrap().on_start_hook = Some(hook);
        }

        fn set_on_send_hook(&self, hook: SendHook) {
            self.inner.lock().unwrap().on_send_hook = Some(hook);
        }

        fn set_on_post_extract_hook(&self, hook: ExtractHook) {
            self.inner.lock().unwrap().on_post_extract_hook = Some(hook);
        }

        fn set_busy_override(&self, session_id: &str, busy: bool) {
            self.inner
                .lock()
                .unwrap()
                .busy_overrides
                .insert(session_id.trim().to_string(), busy);
        }

        fn clear_session_output(&self, session_id: &str) {
            let mut g = self.inner.lock().unwrap();
            let sid = session_id.trim();
            g.outputs.remove(sid);
            if let Some(s) = g.sessions.get_mut(sid) {
                s.summary.clear();
            }
        }

        fn set_on_stop_hook(&self, hook: StopHook) {
            self.inner.lock().unwrap().on_stop_hook = Some(hook);
        }

        fn push_send_error(&self, err: WorkflowError) {
            self.inner.lock().unwrap().send_errors.push_back(err);
        }

        fn start_calls(&self) -> Vec<RecordedStartCall> {
            self.inner.lock().unwrap().start_calls.clone()
        }

        fn send_calls(&self) -> Vec<RecordedSendCall> {
            self.inner.lock().unwrap().send_calls.clone()
        }

        fn stop_calls(&self) -> Vec<String> {
            self.inner.lock().unwrap().stop_calls.clone()
        }

        fn set_resolve_step_attachments(&self, enabled: bool) {
            self.inner.lock().unwrap().resolve_step_attachments = enabled;
        }

        fn attachment_validate_calls(&self) -> Vec<(String, Option<String>)> {
            self.inner.lock().unwrap().attachment_validate_calls.clone()
        }
    }

    impl WorkflowSessionRunner for FakeRunner {
        fn validate_workspace_path(
            &self,
            raw_path: &str,
        ) -> Result<(String, String), WorkflowError> {
            self.maybe_probe("");
            let trimmed = raw_path.trim().trim_end_matches('/');
            if trimmed.is_empty() {
                return Err(WorkflowError::InvalidInput {
                    code: "invalid_workspace",
                    message: "workspacePath is required".to_string(),
                });
            }
            let name = trimmed.rsplit('/').next().unwrap_or(trimmed).to_string();
            Ok((trimmed.to_string(), name))
        }

        fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
            self.maybe_probe(session_id);
            self.inner
                .lock()
                .unwrap()
                .sessions
                .get(session_id.trim())
                .cloned()
        }

        fn is_session_busy(&self, session_id: &str) -> bool {
            self.maybe_probe(session_id);
            let g = self.inner.lock().unwrap();
            let sid = session_id.trim();
            if let Some(ov) = g.busy_overrides.get(sid) {
                return *ov;
            }
            g.sessions.get(sid).is_some_and(|s| s.is_local_busy)
        }

        fn extract_session_output(&self, session_id: &str) -> String {
            self.maybe_probe(session_id);
            let (out, hook, engine_opt) = {
                let mut g = self.inner.lock().unwrap();
                let sid = session_id.trim();
                let out = if let Some(out) = g.outputs.get(sid) {
                    out.clone()
                } else {
                    g.sessions
                        .get(sid)
                        .map(|s| s.summary.clone())
                        .unwrap_or_default()
                };
                let hook = g.on_post_extract_hook.take();
                let engine_opt = g.engine_slot.clone();
                (out, hook, engine_opt)
            };
            if let (Some(cb), Some(engine)) = (hook, engine_opt) {
                cb(session_id, &engine);
            }
            out
        }

        fn validate_and_normalize_step_attachments(
            &self,
            attachments: &[crate::models::PromptAttachment],
            workspace_path: &str,
            allowed_workflow_run_id: Option<&str>,
        ) -> Result<Vec<crate::models::PromptAttachment>, WorkflowError> {
            let enabled = {
                let mut g = self.inner.lock().unwrap();
                let enabled = g.resolve_step_attachments;
                if enabled {
                    g.attachment_validate_calls.push((
                        workspace_path.to_string(),
                        allowed_workflow_run_id.map(str::to_string),
                    ));
                }
                enabled
            };
            if !enabled {
                return Ok(attachments.to_vec());
            }
            // Mirror `ServerWorkflowRunner`: resolve against the workspace the
            // engine selected for this step (run ws or target session ws).
            let resolved = crate::workspace_files::resolve_prompt_attachments(
                None,
                None,
                Some(workspace_path),
                attachments,
                None,
                None,
                None,
                allowed_workflow_run_id,
            )
            .map_err(crate::workflow::map_attachment_error_to_workflow)?;
            Ok(resolved.into_iter().map(|r| r.attachment).collect())
        }

        fn start_new_session(
            &self,
            params: WorkflowStartSessionParams,
        ) -> Result<String, WorkflowError> {
            self.maybe_probe("");
            let (sid, hook, engine_opt) = {
                let mut g = self.inner.lock().unwrap();
                if let Some(err) = g.start_errors.pop_front() {
                    return Err(err);
                }
                let seq = g.next_seq;
                g.next_seq += 1;
                let sid = format!("fake-sess-{seq}");
                let sess = WorkflowSessionRef {
                    id: sid.clone(),
                    workspace_path: params.workspace_path.clone(),
                    project_name: params
                        .workspace_path
                        .rsplit('/')
                        .next()
                        .unwrap_or("proj")
                        .to_string(),
                    title: params.session_title.clone().unwrap_or_default(),
                    summary: String::new(),
                    agent_type: params.agent_type.clone(),
                    status: SessionStatus::Running,
                    is_local_busy: true,
                    is_external_busy: false,
                    has_queued_prompts: false,
                    parent_session_id: params.parent_session_id.clone().unwrap_or_default(),
                    group_id: params.group_id.clone().unwrap_or_default(),
                };
                g.sessions.insert(sid.clone(), sess);
                g.start_calls.push(RecordedStartCall {
                    agent_type: params.agent_type,
                    workspace_path: params.workspace_path,
                    prompt: params.prompt,
                    model: params.model,
                    hidden_context: params.hidden_context,
                    session_title: params.session_title,
                    parent_session_id: params.parent_session_id,
                    group_id: params.group_id,
                    attachments: params.attachments,
                    workflow_run_id: params.workflow_run_id,
                    created_session_id: sid.clone(),
                });
                let hook = g.on_start_hook.take();
                let engine_opt = g.engine_slot.clone();
                (sid, hook, engine_opt)
            };
            if let (Some(cb), Some(engine)) = (hook, engine_opt) {
                cb(&sid, &engine);
            }
            Ok(sid)
        }

        fn send_prompt(&self, params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
            self.maybe_probe(&params.session_id);
            let session_id = params.session_id.clone();
            let (hook, engine_opt) = {
                let mut g = self.inner.lock().unwrap();
                if let Some(err) = g.send_errors.pop_front() {
                    return Err(err);
                }
                if let Some(s) = g.sessions.get_mut(session_id.as_str()) {
                    s.status = SessionStatus::Running;
                    s.is_local_busy = true;
                }
                g.send_calls.push(RecordedSendCall {
                    session_id: params.session_id,
                    workspace_path: params.workspace_path,
                    prompt: params.prompt,
                    model: params.model,
                    hidden_context: params.hidden_context,
                    attachments: params.attachments,
                    workflow_run_id: params.workflow_run_id,
                });
                let hook = g.on_send_hook.take();
                let engine_opt = g.engine_slot.clone();
                (hook, engine_opt)
            };
            if let (Some(cb), Some(engine)) = (hook, engine_opt) {
                cb(&session_id, &engine);
            }
            Ok(())
        }

        fn stop_session(&self, session_id: &str) -> bool {
            self.maybe_probe(session_id);
            let hook = {
                let mut g = self.inner.lock().unwrap();
                g.stop_calls.push(session_id.to_string());
                if let Some(s) = g.sessions.get_mut(session_id) {
                    s.status = SessionStatus::Idle;
                    s.is_local_busy = false;
                }
                g.on_stop_hook.take()
            };
            if let Some(cb) = hook {
                cb(session_id);
            }
            true
        }
    }

    #[derive(Default)]
    struct FakeNotifierState {
        state_changes: usize,
        pushes: Vec<WorkflowPushAlert>,
        sweeps: usize,
    }

    #[derive(Clone, Default)]
    struct FakeNotifier {
        inner: Arc<Mutex<FakeNotifierState>>,
    }

    impl FakeNotifier {
        fn new() -> Self {
            Self::default()
        }

        fn state_changes(&self) -> usize {
            self.inner.lock().unwrap().state_changes
        }

        fn pushes(&self) -> Vec<WorkflowPushAlert> {
            self.inner.lock().unwrap().pushes.clone()
        }

        fn sweeps(&self) -> usize {
            self.inner.lock().unwrap().sweeps
        }
    }

    impl WorkflowNotifier for FakeNotifier {
        fn on_state_changed(&self) {
            self.inner.lock().unwrap().state_changes += 1;
        }

        fn on_push(&self, alert: WorkflowPushAlert) {
            self.inner.lock().unwrap().pushes.push(alert);
        }

        fn sweep_auto_approve_for_run(&self) {
            self.inner.lock().unwrap().sweeps += 1;
        }
    }

    fn make_engine(
        env: &TestEnv,
        runner: Arc<FakeRunner>,
        notifier: Arc<FakeNotifier>,
    ) -> WorkflowEngine {
        let engine = WorkflowEngine::new(WorkflowEngineConfig {
            paths: env.paths.clone(),
            settings_store: Some(Arc::clone(&env.store)),
            runner: Some(runner.clone()),
            notifier: Some(notifier),
            node_id: String::new(),
        });
        runner.set_engine(engine.clone());
        engine
    }

    #[test]
    fn render_step_prompt_interpolates_single_pass_tail_4000_and_notes() {
        let viet_prefix = "Đầu_".repeat(300); // > 1200 chars
        let viet_tail_4000 = "ăâêôơưđX".repeat(500); // 4000 chars exact
        let prev_out_with_marker = format!("{viet_prefix}MARKER_{{title}}_{viet_tail_4000}");
        let kept_tail = tail_chars(&prev_out_with_marker, MAX_PREV_OUTPUT_CHARS);
        assert_eq!(kept_tail.chars().count(), MAX_PREV_OUTPUT_CHARS);

        let run = WorkflowRun {
            id: "wfr-1".to_string(),
            input_title: "  Auth Refactor  ".to_string(),
            input_description: "  Fix {{title}} bug  ".to_string(),
            initial_output: "initial".to_string(),
            steps: vec![
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "s0".to_string(),
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Completed,
                    note: "old note before agent step".to_string(),
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "s1".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Build".to_string(),
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Completed,
                    output_summary: prev_out_with_marker,
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "s2".to_string(),
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Completed,
                    note: "  First check note  ".to_string(),
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "s3".to_string(),
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Completed,
                    note: "  Second check note  ".to_string(),
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "s4".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Title={{title}}\nDesc={{description}}\nPrev={{prev_output}}\nCP={{checkpoint_note}}".to_string(),
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Pending,
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "s5".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "No cp var: {{title}}".to_string(),
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Pending,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let rendered_4 = render_step_prompt(&run, 4, "  Please add tests  ");
        assert!(rendered_4.contains("Title=Auth Refactor"));
        // Single-pass: {{title}} inside description must NOT be double-interpolated.
        assert!(rendered_4.contains("Desc=Fix {{title}} bug"));
        assert!(rendered_4.contains(&format!("Prev={kept_tail}")));
        assert!(!rendered_4.contains("Đầu_"));
        assert!(rendered_4.contains("CP=First check note\n\nSecond check note"));
        assert!(!rendered_4.contains("old note before agent step"));
        assert!(!rendered_4.contains("Additional instructions from reviewer:"));
        assert!(rendered_4.ends_with("\n\nAdditional note from reviewer:\nPlease add tests"));

        // Re-check auto-append reviewer instructions when {{checkpoint_note}} is omitted.
        let run_cp_auto = WorkflowRun {
            steps: vec![
                run.steps[1].clone(),
                run.steps[2].clone(),
                run.steps[5].clone(),
            ],
            ..run.clone()
        };
        let rendered_auto = render_step_prompt(&run_cp_auto, 2, "Retry note");
        assert_eq!(
            rendered_auto,
            "No cp var: Auth Refactor\n\nAdditional instructions from reviewer:\nFirst check note\n\nAdditional note from reviewer:\nRetry note"
        );

        // Helper checks: tool-only filtering & live > messages > summary priority.
        assert!(is_tool_only_message_content("Running command: cargo test"));
        assert!(is_tool_only_message_content("Tool: read_file"));
        assert!(is_tool_only_message_content("Chạy lệnh: ls"));
        assert!(is_tool_only_message_content("Công cụ: edit_file"));
        assert!(!is_tool_only_message_content(
            "Implemented auth middleware."
        ));

        let msgs = vec![
            ChatMessage {
                role: "assistant".to_string(),
                content: "Real earlier response".to_string(),
                ..Default::default()
            },
            ChatMessage {
                role: "assistant".to_string(),
                content: "Running command: cargo test".to_string(),
                tool_name: "run_command".to_string(),
                ..Default::default()
            },
            ChatMessage {
                role: "assistant".to_string(),
                content: "edit_file: main.rs".to_string(),
                tool_name: "edit_file".to_string(),
                ..Default::default()
            },
        ];
        assert_eq!(
            extract_latest_assistant_output(Some("Live final answer"), &msgs, "Fallback summary"),
            "Live final answer"
        );
        assert_eq!(
            extract_latest_assistant_output(None, &msgs, "Fallback summary"),
            "Real earlier response"
        );
        assert_eq!(
            extract_latest_assistant_output(Some("Tool: ping"), &[], "Fallback summary"),
            "Fallback summary"
        );

        let long_prefix = "```json\n{\"tasks\":[";
        let long_body = "x".repeat(5_000);
        let long_answer = format!("{long_prefix}\"{long_body}\"]}}\n```");
        assert_eq!(
            extract_latest_assistant_output(Some(&long_answer), &[], "")
                .chars()
                .count(),
            MAX_PREV_OUTPUT_CHARS
        );
        assert_eq!(
            extract_latest_assistant_output_with_limit(
                Some(&long_answer),
                &[],
                "",
                MAX_PLANNING_OUTPUT_CHARS,
            ),
            long_answer
        );
        let long_msgs = vec![ChatMessage {
            role: "assistant".to_string(),
            content: long_answer.clone(),
            ..Default::default()
        }];
        assert_eq!(
            extract_latest_assistant_output_with_limit(
                None,
                &long_msgs,
                "",
                MAX_PLANNING_OUTPUT_CHARS,
            ),
            long_answer
        );

        assert!(build_dispatched_prompt(None, "Prompt").is_none());
        let wrapped = build_dispatched_prompt(Some("Role directive"), "Prompt").unwrap();
        assert!(wrapped.contains("Role directive"));
        assert!(wrapped.ends_with("Prompt"));
    }

    #[test]
    fn engine_runs_multi_step_continue_new_sub_1_level_and_checkpoint() {
        let env = TestEnv::new("multi-step");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier.clone());

        // Pre-seed a root session and its child session; if run has parent_session_id = child,
        // NewSub must flatten it to root (1-level hierarchy!).
        runner.insert_session(WorkflowSessionRef {
            id: "existing-root".to_string(),
            workspace_path: "/ws/demo".to_string(),
            project_name: "demo".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            ..Default::default()
        });
        runner.insert_session(WorkflowSessionRef {
            id: "existing-child".to_string(),
            workspace_path: "/ws/demo".to_string(),
            project_name: "demo".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            parent_session_id: "existing-root".to_string(),
            ..Default::default()
        });

        let long_base = "Base".to_string() + &"x".repeat(205);
        let run = engine
            .start_run(
                StartRunInput {
                    name: "Full Flow".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    session_title: "Base".to_string(),
                    parent_session_id: "existing-child".to_string(),
                    input_title: "Feature A".to_string(),
                    steps: vec![
                        WorkflowStepSpec {
                            title: "Build".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Build {{title}}".to_string(),
                            session_mode: Some(WorkflowSessionMode::New),
                            model: "gemini-2.5-pro".to_string(),
                            hidden_context: "Be thorough".to_string(),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Sub Review".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Review {{prev_output}}".to_string(),
                            session_mode: Some(WorkflowSessionMode::NewSub),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Legacy task status".to_string(),
                            kind: WorkflowStepKind::UpdateTaskStatus,
                            target_status: "review".to_string(),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Human Gate".to_string(),
                            kind: WorkflowStepKind::Checkpoint,
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Apply Fix".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Fix using {{checkpoint_note}} and {{prev_output}}".to_string(),
                            session_mode: Some(WorkflowSessionMode::Continue),
                            hidden_context: "Verify tests".to_string(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        assert_eq!(run.parent_session_id, "existing-root");
        engine.wait_dispatches_for_test();

        let s0_call = runner.start_calls()[0].clone();
        assert_eq!(s0_call.agent_type, AgentType::Antigravity);
        assert_eq!(s0_call.model.as_deref(), Some("gemini-2.5-pro"));
        assert_eq!(s0_call.hidden_context.as_deref(), Some("Be thorough"));
        assert_eq!(s0_call.parent_session_id.as_deref(), Some("existing-root"));
        assert!(s0_call.group_id.is_none());

        let s0 = s0_call.created_session_id;
        runner.set_session_idle(&s0, "Built Feature A");
        assert!(engine.handle_session_completed(&s0, BASE_TS + 2_000));
        engine.wait_dispatches_for_test();

        // Step 1 (new_sub) must flatten parent to existing-root and build "Base — Sub Review".
        let s1_call = &runner.start_calls()[1];
        assert_eq!(s1_call.parent_session_id.as_deref(), Some("existing-root"));
        assert_eq!(s1_call.session_title.as_deref(), Some("Base — Sub Review"));
        assert!(s1_call.prompt.contains("Review Built Feature A"));

        let s1 = s1_call.created_session_id.clone();
        runner.set_session_idle(&s1, "Review notes ready");
        assert!(engine.handle_session_completed(&s1, BASE_TS + 3_000));
        engine.wait_dispatches_for_test();

        // Step 2 (update_task_status) should be Skipped("No linked Task"), Step 3 WaitingCheckpoint.
        let at_cp = engine.get_run(&run.id).unwrap();
        assert_eq!(at_cp.status, WorkflowRunStatus::WaitingCheckpoint);
        assert_eq!(at_cp.current_step_index, 3);
        assert_eq!(at_cp.steps[2].status, WorkflowStepStatus::Skipped);
        assert_eq!(at_cp.steps[2].note, "No linked Task");
        assert_eq!(at_cp.steps[3].status, WorkflowStepStatus::Waiting);
        assert!(
            notifier
                .pushes()
                .iter()
                .any(|p| p.tag.starts_with("wf-cp-") && p.kind == "warn")
        );

        // Decide checkpoint -> Continue with note -> Step 4 (continue on s1) -> Completed.
        let resumed = engine
            .decide_checkpoint(
                &run.id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Continue,
                    note: "Ship with strict checks".to_string(),
                    ..Default::default()
                },
                BASE_TS + 4_000,
            )
            .unwrap();
        assert_eq!(resumed.status, WorkflowRunStatus::Running);
        engine.wait_dispatches_for_test();

        let send_calls = runner.send_calls();
        assert_eq!(send_calls.len(), 1);
        assert_eq!(send_calls[0].session_id, s1);
        assert_eq!(send_calls[0].workspace_path, "/ws/demo");
        assert_eq!(send_calls[0].model, None);
        assert_eq!(
            send_calls[0].hidden_context.as_deref(),
            Some("Verify tests")
        );
        assert!(
            send_calls[0]
                .prompt
                .contains("Fix using Ship with strict checks and Review notes ready")
        );

        runner.set_session_idle(&s1, "All fixed");
        assert!(engine.handle_session_completed(&s1, BASE_TS + 5_000));
        engine.wait_dispatches_for_test();

        let finished = engine.get_run(&run.id).unwrap();
        assert_eq!(finished.status, WorkflowRunStatus::Completed);
        assert!(finished.finished_at_ms.is_some());
        assert!(notifier.state_changes() >= 4);
        assert!(
            notifier
                .pushes()
                .iter()
                .any(|p| p.tag == format!("wf-done-{}", run.id) && p.kind == "done")
        );

        // Also check <= 200 char title cap on oversized Base + Step AND NewSub step 0 fallback preserving group_id.
        let long_run = engine
            .start_run(
                StartRunInput {
                    name: "Long Title".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    group_id: "grp-1".to_string(),
                    session_title: long_base,
                    steps: vec![WorkflowStepSpec {
                        title: "Step Title".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Go".to_string(),
                        session_mode: Some(WorkflowSessionMode::NewSub),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 6_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();
        let last_start = runner.start_calls().last().unwrap().clone();
        assert_eq!(last_start.group_id.as_deref(), Some("grp-1"));
        assert!(last_start.parent_session_id.is_none());
        assert!(
            last_start
                .session_title
                .as_ref()
                .is_some_and(|t| t.chars().count() <= MAX_WORKFLOW_SESSION_TITLE_CHARS)
        );
        let _ = engine.cancel_run(
            &long_run.id,
            CancelRunInput {
                stop_active_session: false,
            },
            BASE_TS + 6_100,
        );
        engine.shutdown();
    }

    #[test]
    fn checkpoint_retry_rewinds_steps_with_reuse_or_new_session_and_cancel_stops() {
        let env = TestEnv::new("cp-retry-cancel");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Rewind Test".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![
                        WorkflowStepSpec {
                            title: "Step 0".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Do step 0".to_string(),
                            session_mode: Some(WorkflowSessionMode::New),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Step 1".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Do step 1 {{prev_output}}".to_string(),
                            session_mode: Some(WorkflowSessionMode::Continue),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Review".to_string(),
                            kind: WorkflowStepKind::Checkpoint,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();

        let s0 = runner.start_calls()[0].created_session_id.clone();
        runner.set_session_idle(&s0, "Out 0");
        assert!(engine.handle_session_completed(&s0, BASE_TS + 2_000));
        engine.wait_dispatches_for_test();

        runner.set_session_idle(&s0, "Out 1");
        assert!(engine.handle_session_completed(&s0, BASE_TS + 3_000));
        engine.wait_dispatches_for_test();

        // Rewind to Step 0 with Reuse.
        let rewound = engine
            .decide_checkpoint(
                &run.id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Retry,
                    target_step_index: Some(0),
                    retry_session_mode: Some(WorkflowRetrySessionMode::Reuse),
                    note: "Try again carefully".to_string(),
                },
                BASE_TS + 4_000,
            )
            .unwrap();
        assert_eq!(rewound.current_step_index, 0);
        assert!(rewound.steps[1].output_summary.is_empty());
        assert!(rewound.steps[1].error_message.is_empty());
        assert_eq!(rewound.steps[1].status, WorkflowStepStatus::Pending);
        engine.wait_dispatches_for_test();

        // Reused session s0 via send_prompt with retry note.
        assert_eq!(runner.send_calls().last().unwrap().session_id, s0);
        assert!(
            runner
                .send_calls()
                .last()
                .unwrap()
                .prompt
                .contains("Additional note from reviewer:\nTry again carefully")
        );

        runner.set_session_idle(&s0, "Out 0 retry");
        assert!(engine.handle_session_completed(&s0, BASE_TS + 5_000));
        engine.wait_dispatches_for_test();

        // Reach checkpoint again, then test omitted target_step_index + Retry(New).
        runner.set_session_idle(&s0, "Out 1 retry");
        assert!(engine.handle_session_completed(&s0, BASE_TS + 5_500));
        engine.wait_dispatches_for_test();

        engine
            .decide_checkpoint(
                &run.id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Retry,
                    target_step_index: None,
                    retry_session_mode: Some(WorkflowRetrySessionMode::New),
                    note: "Fresh session for step 1".to_string(),
                },
                BASE_TS + 5_800,
            )
            .unwrap();
        engine.wait_dispatches_for_test();
        let s_new = runner
            .start_calls()
            .last()
            .unwrap()
            .created_session_id
            .clone();
        assert_ne!(s_new, s0);

        // Now Step 1 is running on s_new -> cancel_run(stop_active_session: true) with re-entrant stop.
        let engine_for_stop = engine.clone();
        let reentrant_flag = Arc::new(AtomicBool::new(false));
        let reentrant_clone = Arc::clone(&reentrant_flag);
        runner.set_on_stop_hook(Box::new(move |sid| {
            let _ = engine_for_stop.handle_session_stopped(sid, BASE_TS + 6_000);
            reentrant_clone.store(true, Ordering::SeqCst);
        }));

        let cancelled = engine
            .cancel_run(
                &run.id,
                CancelRunInput {
                    stop_active_session: true,
                },
                BASE_TS + 6_000,
            )
            .unwrap();
        assert_eq!(cancelled.status, WorkflowRunStatus::Cancelled);
        assert!(cancelled.finished_at_ms.is_some());
        assert_eq!(cancelled.steps[1].status, WorkflowStepStatus::Skipped);
        assert_eq!(cancelled.steps[2].status, WorkflowStepStatus::Skipped);
        assert!(reentrant_flag.load(Ordering::SeqCst));
        assert_eq!(runner.stop_calls(), vec![s_new]);
        engine.shutdown();
    }

    #[test]
    fn attach_session_id_and_existing_enforce_local_busy_queue_and_external_ide_guards() {
        let env = TestEnv::new("guards-fifo");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        runner.insert_session(WorkflowSessionRef {
            id: "sess-queued".to_string(),
            workspace_path: "/ws/demo".to_string(),
            has_queued_prompts: true,
            ..Default::default()
        });
        runner.insert_session(WorkflowSessionRef {
            id: "sess-ext".to_string(),
            workspace_path: "/ws/demo".to_string(),
            status: SessionStatus::Running,
            is_external_busy: true,
            ..Default::default()
        });
        runner.insert_session(WorkflowSessionRef {
            id: "sess-local-busy".to_string(),
            workspace_path: "/ws/demo".to_string(),
            status: SessionStatus::Running,
            is_local_busy: true,
            ..Default::default()
        });
        runner.insert_session(WorkflowSessionRef {
            id: "sess-target".to_string(),
            workspace_path: "/ws/demo".to_string(),
            status: SessionStatus::Running,
            is_local_busy: true,
            ..Default::default()
        });

        let step_placeholder = vec![WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "Next {{prev_output}}".to_string(),
            session_mode: Some(WorkflowSessionMode::Continue),
            ..Default::default()
        }];

        // Reject queued & external busy for attach_session_id.
        let err_q = engine
            .start_run(
                StartRunInput {
                    name: "Queued".to_string(),
                    attach_session_id: "sess-queued".to_string(),
                    steps: step_placeholder.clone(),
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap_err();
        assert_eq!(err_q.code(), Some("session_has_queue"));

        let err_ext = engine
            .start_run(
                StartRunInput {
                    name: "External".to_string(),
                    attach_session_id: "sess-ext".to_string(),
                    steps: step_placeholder.clone(),
                    ..Default::default()
                },
                BASE_TS + 1_001,
            )
            .unwrap_err();
        assert_eq!(err_ext.code(), Some("session_active"));

        // Reject queued & external busy for Existing step too.
        let err_existing_q = engine
            .start_run(
                StartRunInput {
                    name: "Existing Queued".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Use queued".to_string(),
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "sess-queued".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_002,
            )
            .unwrap_err();
        assert_eq!(err_existing_q.code(), Some("session_has_queue"));

        let err_existing_ext = engine
            .start_run(
                StartRunInput {
                    name: "Existing Ext".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Use ext".to_string(),
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "sess-ext".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_003,
            )
            .unwrap_err();
        assert_eq!(err_existing_ext.code(), Some("session_active"));

        // Attach to local busy session -> waiting_current_turn = true, current_step_index = -1.
        let attached_run = engine
            .start_run(
                StartRunInput {
                    name: "Attach Busy".to_string(),
                    attach_session_id: "sess-local-busy".to_string(),
                    steps: step_placeholder.clone(),
                    ..Default::default()
                },
                BASE_TS + 2_000,
            )
            .unwrap();
        assert!(attached_run.waiting_current_turn);
        assert_eq!(attached_run.current_step_index, -1);
        assert!(runner.send_calls().is_empty());

        // Second attach to same active session must return session_in_workflow.
        let err_dup_attach = engine
            .start_run(
                StartRunInput {
                    name: "Dup Attach".to_string(),
                    attach_session_id: "sess-local-busy".to_string(),
                    steps: step_placeholder,
                    ..Default::default()
                },
                BASE_TS + 2_100,
            )
            .unwrap_err();
        assert_eq!(err_dup_attach.code(), Some("session_in_workflow"));

        runner.set_session_idle("sess-local-busy", "Initial turn answer");
        assert!(engine.handle_session_completed("sess-local-busy", BASE_TS + 2_500));
        engine.wait_dispatches_for_test();

        let after_attach = engine.get_run(&attached_run.id).unwrap();
        assert!(!after_attach.waiting_current_turn);
        assert_eq!(after_attach.current_step_index, 0);
        assert_eq!(after_attach.initial_output, "Initial turn answer");
        assert!(
            runner
                .send_calls()
                .last()
                .unwrap()
                .prompt
                .contains("Next Initial turn answer")
        );

        // FIFO queue for 2 runs targeting busy sess-target.
        let r1 = engine
            .start_run(
                StartRunInput {
                    name: "Waiter 1".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "First waiter".to_string(),
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "sess-target".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 3_000,
            )
            .unwrap();
        let r2 = engine
            .start_run(
                StartRunInput {
                    name: "Waiter 2".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Second waiter".to_string(),
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "sess-target".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 3_001,
            )
            .unwrap();
        assert_eq!(r1.waiting_target_session_id, "sess-target");
        assert_eq!(r2.waiting_target_session_id, "sess-target");

        // Target completes -> wakes Waiter 1 only.
        runner.set_session_idle("sess-target", "Target ready");
        assert!(engine.handle_session_completed("sess-target", BASE_TS + 4_000));
        engine.wait_dispatches_for_test();

        let r1_after = engine.get_run(&r1.id).unwrap();
        let r2_after = engine.get_run(&r2.id).unwrap();
        assert!(r1_after.waiting_target_session_id.is_empty());
        assert_eq!(r1_after.steps[0].status, WorkflowStepStatus::Running);
        assert_eq!(r2_after.waiting_target_session_id, "sess-target");
        assert_eq!(r2_after.steps[0].status, WorkflowStepStatus::Waiting);

        // Waiter 1 completes -> wakes Waiter 2.
        runner.set_session_idle("sess-target", "Waiter 1 done");
        assert!(engine.handle_session_completed("sess-target", BASE_TS + 5_000));
        engine.wait_dispatches_for_test();

        assert_eq!(
            engine.get_run(&r1.id).unwrap().status,
            WorkflowRunStatus::Completed
        );
        let r2_woken = engine.get_run(&r2.id).unwrap();
        assert!(r2_woken.waiting_target_session_id.is_empty());
        assert_eq!(r2_woken.steps[0].status, WorkflowStepStatus::Running);
        engine.shutdown();
    }

    #[test]
    fn in_flight_dispatch_early_completion_does_not_hang_run() {
        let env = TestEnv::new("in-flight-early");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        // Fire handle_session_completed SYNCHRONOUSLY inside start_new_session before it returns!
        // Keep status == Running (with is_local_busy == false) to prove early_completed drives completion.
        // Because `new_sid` is not bound until `start_new_session` returns, `consumed` stays `false`
        // (so unrelated pre-existing sessions do not lose push notifications) while still buffering
        // into `early_unmatched_events` for `finish_new_session_dispatch`.
        let runner_for_start = runner.clone();
        runner.set_on_start_hook(Box::new(move |sid, eng| {
            runner_for_start.set_local_busy(sid, false);
            let consumed = eng.handle_session_completed(sid, BASE_TS + 2_000);
            assert!(!consumed);
        }));
        let runner_for_send = runner.clone();
        runner.set_on_send_hook(Box::new(move |sid, eng| {
            runner_for_send.set_local_busy(sid, false);
            let consumed = eng.handle_session_completed(sid, BASE_TS + 3_000);
            assert!(consumed);
        }));

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Early Complete".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![
                        WorkflowStepSpec {
                            title: "Step 0".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Fast step 0".to_string(),
                            session_mode: Some(WorkflowSessionMode::New),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Step 1".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Fast step 1".to_string(),
                            session_mode: Some(WorkflowSessionMode::Continue),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();

        let done = engine.get_run(&run.id).unwrap();
        assert_eq!(done.status, WorkflowRunStatus::Completed);
        assert_eq!(done.steps[0].status, WorkflowStepStatus::Completed);
        assert_eq!(done.steps[1].status, WorkflowStepStatus::Completed);
        engine.shutdown();
    }

    #[test]
    fn reconcile_on_startup_pauses_stale_runs_by_local_busy_only_and_keeps_hub_db_readonly() {
        let env = TestEnv::new("reconcile-startup");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());

        // Snapshot shows status == Running, BUT is_local_busy == false (stale IDE/hub status!).
        runner.insert_session(WorkflowSessionRef {
            id: "sess-hub-stale".to_string(),
            workspace_path: "/ws/demo".to_string(),
            status: SessionStatus::Running,
            is_local_busy: false,
            ..Default::default()
        });
        runner.insert_session(WorkflowSessionRef {
            id: "sess-state-stale".to_string(),
            workspace_path: "/ws/demo".to_string(),
            status: SessionStatus::Running,
            is_local_busy: false,
            ..Default::default()
        });
        runner.insert_session(WorkflowSessionRef {
            id: "sess-still-live".to_string(),
            workspace_path: "/ws/demo".to_string(),
            status: SessionStatus::Running,
            is_local_busy: true,
            ..Default::default()
        });

        // Insert stale Running run in hub.db.
        let hub_run = WorkflowRun {
            id: "wfr-hub-stale".to_string(),
            name: "Hub Stale Run".to_string(),
            node_id: "mac-mini-local".to_string(),
            project_name: "demo".to_string(),
            workspace_path: "/ws/demo".to_string(),
            status: WorkflowRunStatus::Running,
            current_step_index: 0,
            current_session_id: "sess-hub-stale".to_string(),
            session_ids: vec!["sess-hub-stale".to_string()],
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "s0".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "Run".to_string(),
                    ..Default::default()
                },
                status: WorkflowStepStatus::Running,
                session_id: "sess-hub-stale".to_string(),
                ..Default::default()
            }],
            created_at_ms: BASE_TS + 1_000,
            updated_at_ms: BASE_TS + 1_000,
            ..Default::default()
        };
        {
            let conn = Connection::open(&env.paths.hub_db).unwrap();
            conn.execute(
                "INSERT INTO kv_records (bucket, id, payload) VALUES (?1, ?2, ?3)",
                params![
                    BUCKET_WORKFLOW_RUN,
                    hub_run.id,
                    serde_json::to_string(&hub_run).unwrap()
                ],
            )
            .unwrap();
        }
        let hub_bytes_before = std::fs::read(&env.paths.hub_db).unwrap();

        // Insert direct stale run + waiter run + still-live run in state.db.
        let state_run = WorkflowRun {
            id: "wfr-state-stale".to_string(),
            name: "State Stale Run".to_string(),
            node_id: "mac-mini-local".to_string(),
            project_name: "demo".to_string(),
            workspace_path: "/ws/demo".to_string(),
            status: WorkflowRunStatus::Running,
            current_step_index: 0,
            current_session_id: "sess-state-stale".to_string(),
            session_ids: vec!["sess-state-stale".to_string()],
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "s0".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "Run".to_string(),
                    ..Default::default()
                },
                status: WorkflowStepStatus::Running,
                session_id: "sess-state-stale".to_string(),
                ..Default::default()
            }],
            created_at_ms: BASE_TS + 2_000,
            updated_at_ms: BASE_TS + 2_000,
            ..Default::default()
        };
        let waiter_run = WorkflowRun {
            id: "wfr-waiter".to_string(),
            name: "Waiter Run".to_string(),
            node_id: "mac-mini-local".to_string(),
            project_name: "demo".to_string(),
            workspace_path: "/ws/demo".to_string(),
            status: WorkflowRunStatus::Running,
            current_step_index: 0,
            waiting_target_session_id: "sess-state-stale".to_string(),
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "s0".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "Wait".to_string(),
                    session_mode: Some(WorkflowSessionMode::Existing),
                    target_session_id: "sess-state-stale".to_string(),
                    ..Default::default()
                },
                status: WorkflowStepStatus::Waiting,
                ..Default::default()
            }],
            created_at_ms: BASE_TS + 3_000,
            updated_at_ms: BASE_TS + 3_000,
            ..Default::default()
        };
        let live_run = WorkflowRun {
            id: "wfr-live".to_string(),
            name: "Live Run".to_string(),
            node_id: "mac-mini-local".to_string(),
            project_name: "demo".to_string(),
            workspace_path: "/ws/demo".to_string(),
            status: WorkflowRunStatus::Running,
            current_step_index: 0,
            current_session_id: "sess-still-live".to_string(),
            session_ids: vec!["sess-still-live".to_string()],
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "s0".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "Run live".to_string(),
                    ..Default::default()
                },
                status: WorkflowStepStatus::Running,
                session_id: "sess-still-live".to_string(),
                ..Default::default()
            }],
            created_at_ms: BASE_TS + 4_000,
            updated_at_ms: BASE_TS + 4_000,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &state_run).unwrap();
        upsert_workflow_run(&env.store, &waiter_run).unwrap();
        upsert_workflow_run(&env.store, &live_run).unwrap();

        let engine = make_engine(&env, runner, notifier);
        engine.reconcile_on_startup();

        let got_hub = engine.get_run("wfr-hub-stale").unwrap();
        assert_eq!(got_hub.status, WorkflowRunStatus::Paused);
        assert_eq!(got_hub.steps[0].status, WorkflowStepStatus::Failed);
        assert_eq!(
            got_hub.steps[0].error_message,
            "Interrupted by server restart"
        );

        let got_state = engine.get_run("wfr-state-stale").unwrap();
        assert_eq!(got_state.status, WorkflowRunStatus::Paused);
        assert_eq!(
            got_state.steps[0].error_message,
            "Interrupted by server restart"
        );

        let got_waiter = engine.get_run("wfr-waiter").unwrap();
        assert_eq!(got_waiter.status, WorkflowRunStatus::Paused);

        let got_live = engine.get_run("wfr-live").unwrap();
        assert_eq!(got_live.status, WorkflowRunStatus::Running);

        // hub.db must be byte-for-byte untouched!
        assert_eq!(std::fs::read(&env.paths.hub_db).unwrap(), hub_bytes_before);
        engine.shutdown();
    }

    #[test]
    fn auto_approve_sessions_tracks_active_runs_and_clears_on_completion_or_cancel() {
        let env = TestEnv::new("auto-approve");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier.clone());

        let run = engine
            .start_run(
                StartRunInput {
                    name: "AA Run".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    auto_approve: Some(false),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Do work".to_string(),
                        session_mode: Some(WorkflowSessionMode::New),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();
        let sid = runner.start_calls()[0].created_session_id.clone();
        assert!(!engine.auto_approve_session_snapshot().contains(&sid));

        let updated = engine
            .set_run_auto_approve(&run.id, true, BASE_TS + 2_000)
            .unwrap();
        assert!(updated.auto_approve);
        assert!(engine.auto_approve_session_snapshot().contains(&sid));
        assert_eq!(notifier.sweeps(), 1);

        let disabled = engine
            .set_run_auto_approve(&run.id, false, BASE_TS + 3_000)
            .unwrap();
        assert!(!disabled.auto_approve);
        assert!(!engine.auto_approve_session_snapshot().contains(&sid));

        engine
            .set_run_auto_approve(&run.id, true, BASE_TS + 4_000)
            .unwrap();
        assert!(engine.auto_approve_session_snapshot().contains(&sid));
        assert_eq!(notifier.sweeps(), 2);

        runner.set_session_idle(&sid, "Finished");
        assert!(engine.handle_session_completed(&sid, BASE_TS + 5_000));
        engine.wait_dispatches_for_test();
        assert!(!engine.auto_approve_session_snapshot().contains(&sid));

        // Second run: clears on cancel too.
        let run2 = engine
            .start_run(
                StartRunInput {
                    name: "AA Cancel".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    auto_approve: Some(true),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Work".to_string(),
                        session_mode: Some(WorkflowSessionMode::New),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 6_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();
        let sid2 = runner.start_calls()[1].created_session_id.clone();
        assert!(engine.auto_approve_session_snapshot().contains(&sid2));

        engine
            .cancel_run(
                &run2.id,
                CancelRunInput {
                    stop_active_session: false,
                },
                BASE_TS + 7_000,
            )
            .unwrap();
        assert!(!engine.auto_approve_session_snapshot().contains(&sid2));
        engine.shutdown();
    }

    #[test]
    fn pause_resume_retry_skip_update_steps_and_project_controls() {
        let env = TestEnv::new("controls");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        // Template CRUD + validation + filters.
        let tpl = engine
            .create_template(
                TemplateInput {
                    name: "Code & Review".to_string(),
                    description: "Standard".to_string(),
                    default_project_name: "alpha".to_string(),
                    auto_approve: true,
                    steps: vec![WorkflowStepSpec {
                        title: "Step 0".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "S0".to_string(),
                        session_mode: Some(WorkflowSessionMode::New),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 500,
            )
            .unwrap();
        assert_eq!(engine.list_templates().unwrap().len(), 1);
        let tpl_updated = engine
            .update_template(
                &tpl.id,
                TemplateInput {
                    name: "Code & Review v2".to_string(),
                    steps: tpl.steps.clone(),
                    ..Default::default()
                },
                BASE_TS + 600,
            )
            .unwrap();
        assert_eq!(
            engine.get_template(&tpl.id).unwrap().name,
            "Code & Review v2"
        );
        assert_eq!(tpl_updated.created_at_ms, BASE_TS + 500);

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Controls Run".to_string(),
                    workspace_path: "/ws/alpha".to_string(),
                    steps: vec![
                        WorkflowStepSpec {
                            title: "Step 0".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "S0".to_string(),
                            session_mode: Some(WorkflowSessionMode::New),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Step 1".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "S1".to_string(),
                            session_mode: Some(WorkflowSessionMode::Continue),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Step 2".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "S2".to_string(),
                            session_mode: Some(WorkflowSessionMode::Continue),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();
        let s0 = runner.start_calls()[0].created_session_id.clone();

        assert_eq!(
            engine
                .list_runs(Some("active"), Some("alpha"), Some(&s0))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(engine.list_runs_for_state(30).unwrap().len(), 1);

        // While Step 0 is Running: locked = true, editable_start = 1, active delete = Conflict.
        assert!(engine.is_session_locked_by_running_step(&s0));
        assert!(engine.has_active_run_for_session(&s0));
        assert_eq!(
            WorkflowEngine::find_editable_step_start_index(&engine.get_run(&run.id).unwrap()),
            1
        );
        assert!(matches!(
            engine.delete_run(&run.id, BASE_TS + 1_100),
            Err(WorkflowError::Conflict { .. })
        ));

        // Pause -> locked = false, still has_active_run_for_session = true.
        let paused = engine.pause_run(&run.id, BASE_TS + 1_200).unwrap();
        assert_eq!(paused.status, WorkflowRunStatus::Paused);
        assert!(!engine.is_session_locked_by_running_step(&s0));
        assert!(engine.has_active_run_for_session(&s0));

        // UpdateRunSteps: editable_start = 1 (> 0), keeps locked Step 0, allows empty tail.
        let trimmed = engine
            .update_run_steps(&run.id, Vec::new(), BASE_TS + 1_300)
            .unwrap();
        assert_eq!(trimmed.steps.len(), 1);
        assert_eq!(trimmed.steps[0].spec.title, "Step 0");

        // Re-append 2 steps after Step 0.
        let expanded = engine
            .update_run_steps(
                &run.id,
                vec![
                    WorkflowStepSpec {
                        title: "Tail 1".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "T1".to_string(),
                        session_mode: Some(WorkflowSessionMode::Continue),
                        ..Default::default()
                    },
                    WorkflowStepSpec {
                        title: "Tail 2".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "T2".to_string(),
                        session_mode: Some(WorkflowSessionMode::Continue),
                        ..Default::default()
                    },
                ],
                BASE_TS + 1_400,
            )
            .unwrap();
        assert_eq!(expanded.steps.len(), 3);

        // Resume while Step 0 completed while paused.
        runner.set_session_idle(&s0, "Step 0 done");
        let resumed = engine
            .resume_run(&run.id, ResumeRunInput::default(), BASE_TS + 1_500)
            .unwrap();
        engine.wait_dispatches_for_test();
        assert_eq!(resumed.status, WorkflowRunStatus::Running);
        assert_eq!(engine.get_run(&run.id).unwrap().current_step_index, 1);

        // Error on Step 1 -> Retry(Reuse) and Retry(New).
        runner.set_session_error(&s0, "boom");
        assert!(engine.handle_session_error(&s0, "boom", BASE_TS + 2_000));
        assert_eq!(
            engine.get_run(&run.id).unwrap().status,
            WorkflowRunStatus::Failed
        );

        // First test runner error handling on send_prompt -> Retry(New) opens a new session.
        runner.push_send_error(WorkflowError::RunnerUnavailable("temp fail".to_string()));
        engine
            .resume_run(
                &run.id,
                ResumeRunInput {
                    action: ResumeRunAction::Retry,
                    retry_session_mode: Some(WorkflowRetrySessionMode::Reuse),
                    note: "Retry reuse".to_string(),
                },
                BASE_TS + 2_050,
            )
            .unwrap();
        engine.wait_dispatches_for_test();
        assert_eq!(
            engine.get_run(&run.id).unwrap().status,
            WorkflowRunStatus::Failed
        );

        let retried = engine
            .resume_run(
                &run.id,
                ResumeRunInput {
                    action: ResumeRunAction::Retry,
                    retry_session_mode: Some(WorkflowRetrySessionMode::New),
                    note: "Retry in new session".to_string(),
                },
                BASE_TS + 2_100,
            )
            .unwrap();
        assert_eq!(retried.status, WorkflowRunStatus::Running);
        engine.wait_dispatches_for_test();
        let s1 = runner.start_calls()[1].created_session_id.clone();
        assert_ne!(s1, s0);

        // Error on Step 1 again -> Skip -> moves to Step 2.
        // Change project to /ws/beta so Step 2 (Continue) sees workspace change and opens a new session!
        runner.set_session_error(&s1, "boom 2");
        assert!(engine.handle_session_error(&s1, "boom 2", BASE_TS + 3_000));
        let proj_updated = engine
            .update_run_project(
                &run.id,
                UpdateRunProjectInput {
                    workspace_path: "/ws/beta".to_string(),
                    ..Default::default()
                },
                BASE_TS + 3_100,
            )
            .unwrap();
        assert_eq!(proj_updated.workspace_path, "/ws/beta");
        assert_eq!(proj_updated.project_name, "beta");

        engine
            .resume_run(
                &run.id,
                ResumeRunInput {
                    action: ResumeRunAction::Skip,
                    note: "Skipping broken step".to_string(),
                    ..Default::default()
                },
                BASE_TS + 3_200,
            )
            .unwrap();
        engine.wait_dispatches_for_test();

        let s2_call = runner.start_calls().last().unwrap().clone();
        assert_eq!(s2_call.workspace_path, "/ws/beta");
        let s2 = s2_call.created_session_id;
        runner.set_session_idle(&s2, "Tail 2 done");
        assert!(engine.handle_session_completed(&s2, BASE_TS + 4_000));
        engine.wait_dispatches_for_test();

        assert_eq!(
            engine.get_run(&run.id).unwrap().status,
            WorkflowRunStatus::Completed
        );
        engine.delete_run(&run.id, BASE_TS + 4_100).unwrap();
        assert!(matches!(
            engine.get_run(&run.id),
            Err(WorkflowError::NotFound { .. })
        ));
        engine.delete_template(&tpl.id, BASE_TS + 4_200).unwrap();
        assert!(engine.list_templates().unwrap().is_empty());
        engine.shutdown();
    }

    #[test]
    fn waiting_current_turn_error_and_manual_stop_pause_cleanly_and_unsupported_hub_agent_fails() {
        let env = TestEnv::new("turn-error-stop");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier.clone());

        runner.insert_session(WorkflowSessionRef {
            id: "sess-busy".to_string(),
            workspace_path: "/ws/demo".to_string(),
            status: SessionStatus::Running,
            is_local_busy: true,
            ..Default::default()
        });

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Turn Error Run".to_string(),
                    attach_session_id: "sess-busy".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Next".to_string(),
                        session_mode: Some(WorkflowSessionMode::Continue),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        assert!(run.waiting_current_turn);

        // Current turn errors -> Paused with waiting_current_turn = false and warn push.
        assert!(engine.handle_session_error("sess-busy", "upstream err", BASE_TS + 1_500));
        let paused = engine.get_run(&run.id).unwrap();
        assert_eq!(paused.status, WorkflowRunStatus::Paused);
        assert!(!paused.waiting_current_turn);
        assert_eq!(paused.current_step_index, 0);
        assert_eq!(paused.pause_reason, PAUSE_REASON_TURN_ERROR);
        assert!(
            notifier
                .pushes()
                .iter()
                .any(|p| p.tag == format!("wf-pause-{}", run.id) && p.kind == "warn")
        );

        // Resume runs Step 0; then manual stop pauses Step 0 with Failed("Session stopped manually").
        runner.set_session_idle("sess-busy", "ok");
        engine
            .resume_run(&run.id, ResumeRunInput::default(), BASE_TS + 2_000)
            .unwrap();
        engine.wait_dispatches_for_test();
        assert!(engine.handle_session_stopped("sess-busy", BASE_TS + 2_500));
        let stopped_run = engine.get_run(&run.id).unwrap();
        assert_eq!(stopped_run.status, WorkflowRunStatus::Paused);
        assert_eq!(stopped_run.steps[0].status, WorkflowStepStatus::Failed);
        assert_eq!(stopped_run.steps[0].error_message, ERR_MSG_MANUAL_STOP);

        // Resuming an active run or deleting while active returns InvalidTransition/Conflict.
        assert!(matches!(
            engine.pause_run(&run.id, BASE_TS + 2_600),
            Err(WorkflowError::InvalidTransition { .. })
        ));
        engine
            .cancel_run(&run.id, CancelRunInput::default(), BASE_TS + 2_700)
            .unwrap();

        // Legacy hub.db run with non-Antigravity agent now dispatches cleanly.
        let legacy_run = WorkflowRun {
            id: "wfr-legacy-codex".to_string(),
            name: "Legacy Codex".to_string(),
            node_id: "mac-mini-local".to_string(),
            project_name: "demo".to_string(),
            workspace_path: "/ws/demo".to_string(),
            default_agent: AgentType::Codex,
            status: WorkflowRunStatus::Paused,
            current_step_index: 0,
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "s0".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "Run codex".to_string(),
                    session_mode: Some(WorkflowSessionMode::New),
                    ..Default::default()
                },
                status: WorkflowStepStatus::Pending,
                ..Default::default()
            }],
            created_at_ms: BASE_TS + 3_000,
            updated_at_ms: BASE_TS + 3_000,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &legacy_run).unwrap();
        let resumed = engine
            .resume_run(&legacy_run.id, ResumeRunInput::default(), BASE_TS + 3_100)
            .unwrap();
        engine.wait_dispatches_for_test();
        assert_eq!(resumed.status, WorkflowRunStatus::Running);
        assert_eq!(
            runner.start_calls().last().map(|c| &c.agent_type),
            Some(&AgentType::Codex)
        );
        engine.shutdown();
    }

    #[test]
    fn pending_new_dispatch_does_not_drop_waiters_or_suppress_unrelated_sessions() {
        use std::sync::Condvar;

        let env = TestEnv::new("pending-new-routing");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier.clone());

        // Pre-existing unrelated standalone session + three sessions actively blocking waiters.
        for (sid, busy) in [
            ("s-unrelated", false),
            ("s-wait-complete", true),
            ("s-wait-err", true),
            ("s-wait-stop", true),
        ] {
            runner.insert_session(WorkflowSessionRef {
                id: sid.to_string(),
                workspace_path: "/ws/demo".to_string(),
                project_name: "demo".to_string(),
                agent_type: AgentType::Antigravity,
                status: if busy {
                    SessionStatus::Running
                } else {
                    SessionStatus::Idle
                },
                is_local_busy: busy,
                ..Default::default()
            });
        }

        // Queue Run B, Run C, Run D on distinct target sessions BEFORE Run A starts a New session.
        let run_b = engine
            .start_run(
                StartRunInput {
                    name: "Wait Complete".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "After s-wait-complete".to_string(),
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "s-wait-complete".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 100,
            )
            .unwrap();
        let run_c = engine
            .start_run(
                StartRunInput {
                    name: "Wait Error".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "After s-wait-err".to_string(),
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "s-wait-err".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 200,
            )
            .unwrap();
        let run_d = engine
            .start_run(
                StartRunInput {
                    name: "Wait Stop".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "After s-wait-stop".to_string(),
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "s-wait-stop".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 300,
            )
            .unwrap();
        assert_eq!(run_b.waiting_target_session_id, "s-wait-complete");
        assert_eq!(run_c.waiting_target_session_id, "s-wait-err");
        assert_eq!(run_d.waiting_target_session_id, "s-wait-stop");

        // Block Run A's `start_new_session` dispatch inside a barrier so `in_flight.session_id`
        // stays empty (`has_pending_new_session_dispatch == true`).
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let gate_for_hook = gate.clone();
        runner.set_on_start_hook(Box::new(move |_sid, _eng| {
            let (lock, cvar) = &*gate_for_hook;
            let mut st = lock.lock().unwrap();
            st.0 = true;
            cvar.notify_all();
            while !st.1 {
                st = cvar.wait(st).unwrap();
            }
        }));

        let run_a = engine
            .start_run(
                StartRunInput {
                    name: "Run A New".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Start new".to_string(),
                        session_mode: Some(WorkflowSessionMode::New),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 400,
            )
            .unwrap();

        {
            let (lock, cvar) = &*gate;
            let mut st = lock.lock().unwrap();
            while !st.0 {
                st = cvar.wait(st).unwrap();
            }
        }

        // 1) Unrelated pre-existing session events MUST NOT be swallowed as consumed=true.
        assert!(!engine.handle_session_completed("s-unrelated", BASE_TS + 500));
        assert!(!engine.handle_session_error("s-unrelated", "unrelated err", BASE_TS + 510));
        assert!(!engine.handle_session_stopped("s-unrelated", BASE_TS + 520));

        // 2) Waiters on other sessions MUST wake/pause normally while Run A's New dispatch is pending.
        runner.set_session_idle("s-wait-complete", "Target done");
        assert!(engine.handle_session_completed("s-wait-complete", BASE_TS + 600));
        let run_b_woken = engine.get_run(&run_b.id).unwrap();
        assert!(run_b_woken.waiting_target_session_id.is_empty());
        assert_eq!(run_b_woken.steps[0].status, WorkflowStepStatus::Running);

        assert!(engine.handle_session_error("s-wait-err", "target boom", BASE_TS + 700));
        let run_c_paused = engine.get_run(&run_c.id).unwrap();
        assert_eq!(run_c_paused.status, WorkflowRunStatus::Paused);
        assert_eq!(run_c_paused.pause_reason, PAUSE_REASON_TURN_ERROR);

        assert!(engine.handle_session_stopped("s-wait-stop", BASE_TS + 800));
        let run_d_paused = engine.get_run(&run_d.id).unwrap();
        assert_eq!(run_d_paused.status, WorkflowRunStatus::Paused);
        assert_eq!(run_d_paused.pause_reason, PAUSE_REASON_TURN_STOPPED);

        // Release Run A's barrier and let all dispatches finish cleanly.
        {
            let (lock, cvar) = &*gate;
            let mut st = lock.lock().unwrap();
            st.1 = true;
            cvar.notify_all();
        }
        engine.wait_dispatches_for_test();
        let a_after = engine.get_run(&run_a.id).unwrap();
        assert!(!a_after.current_session_id.is_empty());
        engine.shutdown();
    }

    #[test]
    fn runner_callbacks_never_hold_engine_mutex_and_allow_reentrant_queries() {
        let env = TestEnv::new("reentrant-lock-discipline");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);
        runner.enable_reentrant_probe();

        runner.insert_session(WorkflowSessionRef {
            id: "sess-root".to_string(),
            workspace_path: "/ws/demo".to_string(),
            project_name: "demo".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            ..Default::default()
        });
        runner.insert_session(WorkflowSessionRef {
            id: "sess-child".to_string(),
            workspace_path: "/ws/demo".to_string(),
            project_name: "demo".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Running,
            is_local_busy: true,
            parent_session_id: "sess-root".to_string(),
            ..Default::default()
        });
        runner.insert_session(WorkflowSessionRef {
            id: "sess-existing".to_string(),
            workspace_path: "/ws/existing".to_string(),
            project_name: "existing".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            ..Default::default()
        });

        // 1) start_run with attach_session_id (busy) + parent_session_id + Existing target.
        let run = engine
            .start_run(
                StartRunInput {
                    name: "Reentrant Check".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    attach_session_id: "sess-child".to_string(),
                    parent_session_id: "sess-child".to_string(),
                    steps: vec![
                        WorkflowStepSpec {
                            title: "Existing step".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Use existing".to_string(),
                            session_mode: Some(WorkflowSessionMode::Existing),
                            target_session_id: "sess-existing".to_string(),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Check".to_string(),
                            kind: WorkflowStepKind::Checkpoint,
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Sub step".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Run sub".to_string(),
                            session_mode: Some(WorkflowSessionMode::NewSub),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();

        // 2) handle_session_error with empty error message -> queries session_summary + output.
        assert!(engine.handle_session_error("sess-child", "", BASE_TS + 1_200));

        // 3) resume_run on waiting_current_turn when attached session is now Idle -> advances step 0.
        runner.set_session_idle("sess-child", "attached idle output");
        engine
            .resume_run(&run.id, ResumeRunInput::default(), BASE_TS + 1_500)
            .unwrap();
        engine.wait_dispatches_for_test();

        // 4) pause_run, update_run_steps (with Existing target), update_run_project, resume_run
        // while step 0 is Running (transitioning via Idle output extraction -> hits Checkpoint!).
        engine.pause_run(&run.id, BASE_TS + 1_800).unwrap();
        engine
            .update_run_steps(
                &run.id,
                vec![
                    WorkflowStepSpec {
                        title: "Check".to_string(),
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    },
                    WorkflowStepSpec {
                        title: "Existing edited".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Existing after cp".to_string(),
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "sess-existing".to_string(),
                        ..Default::default()
                    },
                    WorkflowStepSpec {
                        title: "Sub step".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Run sub edited".to_string(),
                        session_mode: Some(WorkflowSessionMode::NewSub),
                        ..Default::default()
                    },
                ],
                BASE_TS + 1_900,
            )
            .unwrap();
        engine
            .update_run_project(
                &run.id,
                UpdateRunProjectInput {
                    workspace_path: "/ws/demo-renamed".to_string(),
                    ..Default::default()
                },
                BASE_TS + 1_950,
            )
            .unwrap();

        runner.set_session_idle("sess-existing", "existing done");
        let at_cp = engine
            .resume_run(&run.id, ResumeRunInput::default(), BASE_TS + 2_000)
            .unwrap();
        assert_eq!(at_cp.status, WorkflowRunStatus::WaitingCheckpoint);

        // 5) decide_checkpoint Retry + Continue + handle_session_completed + cancel_run(stop=true).
        let retried = engine
            .decide_checkpoint(
                &run.id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Retry,
                    retry_session_mode: Some(WorkflowRetrySessionMode::Reuse),
                    ..Default::default()
                },
                BASE_TS + 2_200,
            )
            .unwrap();
        engine.wait_dispatches_for_test();
        assert_eq!(retried.status, WorkflowRunStatus::Running);
        runner.set_session_idle("sess-existing", "existing retry done");
        assert!(engine.handle_session_completed("sess-existing", BASE_TS + 2_500));
        assert_eq!(
            engine.get_run(&run.id).unwrap().status,
            WorkflowRunStatus::WaitingCheckpoint
        );
        engine
            .decide_checkpoint(
                &run.id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Continue,
                    ..Default::default()
                },
                BASE_TS + 2_600,
            )
            .unwrap();
        engine.wait_dispatches_for_test();
        engine
            .cancel_run(
                &run.id,
                CancelRunInput {
                    stop_active_session: true,
                },
                BASE_TS + 2_700,
            )
            .unwrap();

        // 6) reconcile_on_startup on a persisted Running run while re-entrant probe is active.
        let mut stale_run = engine.get_run(&run.id).unwrap();
        stale_run.id = "wfr-reconcile-probe".to_string();
        stale_run.status = WorkflowRunStatus::Running;
        stale_run.waiting_current_turn = true;
        stale_run.current_session_id = "sess-existing".to_string();
        upsert_workflow_run(&env.store, &stale_run).unwrap();
        engine.reconcile_on_startup();
        assert_eq!(
            engine.get_run("wfr-reconcile-probe").unwrap().status,
            WorkflowRunStatus::Paused
        );
        assert!(runner.reentrant_probe_calls() > 10);
        engine.shutdown();
    }

    #[test]
    fn finish_continue_dispatch_wakes_waiters_when_paused_mid_dispatch() {
        use std::sync::Condvar;

        let env = TestEnv::new("paused-mid-dispatch-wake");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        runner.insert_session(WorkflowSessionRef {
            id: "sess-shared".to_string(),
            workspace_path: "/ws/demo".to_string(),
            project_name: "demo".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            ..Default::default()
        });

        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let gate_for_hook = gate.clone();
        runner.set_on_send_hook(Box::new(move |_sid, _eng| {
            let (lock, cvar) = &*gate_for_hook;
            let mut st = lock.lock().unwrap();
            st.0 = true;
            cvar.notify_all();
            while !st.1 {
                st = cvar.wait(st).unwrap();
            }
        }));

        let run_a = engine
            .start_run(
                StartRunInput {
                    name: "Run A Paused Mid Dispatch".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    auto_approve: Some(true),
                    steps: vec![
                        WorkflowStepSpec {
                            title: "Step 0".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Run A prompt".to_string(),
                            session_mode: Some(WorkflowSessionMode::Existing),
                            target_session_id: "sess-shared".to_string(),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Step 1".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Step 1 after pause".to_string(),
                            session_mode: Some(WorkflowSessionMode::Continue),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();

        {
            let (lock, cvar) = &*gate;
            let mut st = lock.lock().unwrap();
            while !st.0 {
                st = cvar.wait(st).unwrap();
            }
        }

        // Queue Run B waiting on `sess-shared` while Run A's `send_prompt` is in flight.
        let run_b = engine
            .start_run(
                StartRunInput {
                    name: "Run B Waiter".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    auto_approve: Some(true),
                    steps: vec![WorkflowStepSpec {
                        title: "Queued step".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Run B prompt".to_string(),
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "sess-shared".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_100,
            )
            .unwrap();
        assert_eq!(run_b.waiting_target_session_id, "sess-shared");

        // Pause Run A mid-dispatch, then deliver early completion on `sess-shared`.
        engine.pause_run(&run_a.id, BASE_TS + 1_200).unwrap();
        runner.set_session_idle("sess-shared", "paused step output");
        assert!(engine.handle_session_completed("sess-shared", BASE_TS + 1_300));

        // Release `send_prompt` barrier -> `finish_continue_dispatch` runs on Paused Run A
        // and must complete Step 0 AND wake Run B + rebuild auto-approve sessions.
        {
            let (lock, cvar) = &*gate;
            let mut st = lock.lock().unwrap();
            st.1 = true;
            cvar.notify_all();
        }
        engine.wait_dispatches_for_test();

        let a_after = engine.get_run(&run_a.id).unwrap();
        assert_eq!(a_after.status, WorkflowRunStatus::Paused);
        assert_eq!(a_after.current_step_index, 1);
        assert_eq!(a_after.steps[0].status, WorkflowStepStatus::Completed);
        assert_eq!(a_after.steps[0].output_summary, "paused step output");

        let b_after = engine.get_run(&run_b.id).unwrap();
        assert!(b_after.waiting_target_session_id.is_empty());
        assert_eq!(b_after.steps[0].status, WorkflowStepStatus::Running);
        assert_eq!(b_after.current_session_id, "sess-shared");
        assert_eq!(runner.send_calls().len(), 2);
        assert!(
            engine
                .auto_approve_session_snapshot()
                .contains("sess-shared")
        );
        engine.shutdown();
    }

    #[test]
    fn early_completed_preserves_live_output_across_continue_and_new_running_and_paused_states() {
        // 1) finish_new_session_dispatch in Running state:
        // `finish_new_session_dispatch` reads pre-lock empty cache, then `handle_session_completed`
        // runs with live output before `lock_mu()`.
        {
            let env = TestEnv::new("early-out-new-running");
            let runner = Arc::new(FakeRunner::new());
            let notifier = Arc::new(FakeNotifier::new());
            let engine = make_engine(&env, runner.clone(), notifier);

            let r_start = runner.clone();
            runner.set_on_start_hook(Box::new(move |sid, _eng| {
                let r_extract = r_start.clone();
                let sid_owned = sid.to_string();
                r_start.set_on_post_extract_hook(Box::new(move |_extracted_sid, eng| {
                    r_extract.set_session_idle(&sid_owned, "live completed output");
                    assert!(!eng.handle_session_completed(&sid_owned, BASE_TS + 2_000));
                }));
            }));

            let run = engine
                .start_run(
                    StartRunInput {
                        name: "New Running Race".to_string(),
                        workspace_path: "/ws/demo".to_string(),
                        steps: vec![
                            WorkflowStepSpec {
                                title: "Step 0".to_string(),
                                kind: WorkflowStepKind::AgentPrompt,
                                prompt: "Start new".to_string(),
                                session_mode: Some(WorkflowSessionMode::New),
                                ..Default::default()
                            },
                            WorkflowStepSpec {
                                title: "Gate".to_string(),
                                kind: WorkflowStepKind::Checkpoint,
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    },
                    BASE_TS + 1_000,
                )
                .unwrap();
            engine.wait_dispatches_for_test();

            let after = engine.get_run(&run.id).unwrap();
            assert_eq!(after.status, WorkflowRunStatus::WaitingCheckpoint);
            assert_eq!(after.steps[0].status, WorkflowStepStatus::Completed);
            assert_eq!(after.steps[0].output_summary, "live completed output");
            engine.shutdown();
        }

        // 2) finish_continue_dispatch in Running state:
        {
            let env = TestEnv::new("early-out-cont-running");
            let runner = Arc::new(FakeRunner::new());
            let notifier = Arc::new(FakeNotifier::new());
            let engine = make_engine(&env, runner.clone(), notifier);

            runner.insert_session(WorkflowSessionRef {
                id: "sess-cont-run".to_string(),
                workspace_path: "/ws/demo".to_string(),
                project_name: "demo".to_string(),
                agent_type: AgentType::Antigravity,
                status: SessionStatus::Idle,
                ..Default::default()
            });

            let r_send = runner.clone();
            runner.set_on_send_hook(Box::new(move |sid, _eng| {
                let r_extract = r_send.clone();
                let sid_owned = sid.to_string();
                r_send.set_on_post_extract_hook(Box::new(move |_extracted_sid, eng| {
                    r_extract.set_session_idle(&sid_owned, "live completed output");
                    assert!(eng.handle_session_completed(&sid_owned, BASE_TS + 2_000));
                }));
            }));

            let run = engine
                .start_run(
                    StartRunInput {
                        name: "Continue Running Race".to_string(),
                        workspace_path: "/ws/demo".to_string(),
                        steps: vec![
                            WorkflowStepSpec {
                                title: "Step 0".to_string(),
                                kind: WorkflowStepKind::AgentPrompt,
                                prompt: "Continue work".to_string(),
                                session_mode: Some(WorkflowSessionMode::Existing),
                                target_session_id: "sess-cont-run".to_string(),
                                ..Default::default()
                            },
                            WorkflowStepSpec {
                                title: "Gate".to_string(),
                                kind: WorkflowStepKind::Checkpoint,
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    },
                    BASE_TS + 1_000,
                )
                .unwrap();
            engine.wait_dispatches_for_test();

            let after = engine.get_run(&run.id).unwrap();
            assert_eq!(after.status, WorkflowRunStatus::WaitingCheckpoint);
            assert_eq!(after.steps[0].status, WorkflowStepStatus::Completed);
            assert_eq!(after.steps[0].output_summary, "live completed output");
            engine.shutdown();
        }

        // 3) finish_new_session_dispatch in Paused state:
        {
            let env = TestEnv::new("early-out-new-paused");
            let runner = Arc::new(FakeRunner::new());
            let notifier = Arc::new(FakeNotifier::new());
            let engine = make_engine(&env, runner.clone(), notifier);

            let r_start = runner.clone();
            runner.set_on_start_hook(Box::new(move |sid, _eng| {
                let r_extract = r_start.clone();
                let sid_owned = sid.to_string();
                r_start.set_on_post_extract_hook(Box::new(move |_extracted_sid, eng| {
                    r_extract.set_session_idle(&sid_owned, "live completed output");
                    assert!(!eng.handle_session_completed(&sid_owned, BASE_TS + 2_000));
                    let rid = eng
                        .list_runs(None, None, None)
                        .unwrap()
                        .into_iter()
                        .find(|r| r.status == WorkflowRunStatus::Running)
                        .unwrap()
                        .id;
                    eng.pause_run(&rid, BASE_TS + 2_100).unwrap();
                }));
            }));

            let run = engine
                .start_run(
                    StartRunInput {
                        name: "New Paused Race".to_string(),
                        workspace_path: "/ws/demo".to_string(),
                        steps: vec![WorkflowStepSpec {
                            title: "Step 0".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Start new paused".to_string(),
                            session_mode: Some(WorkflowSessionMode::New),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    BASE_TS + 1_000,
                )
                .unwrap();
            engine.wait_dispatches_for_test();

            let after = engine.get_run(&run.id).unwrap();
            assert_eq!(after.status, WorkflowRunStatus::Paused);
            assert_eq!(after.steps[0].status, WorkflowStepStatus::Completed);
            assert_eq!(after.steps[0].output_summary, "live completed output");
            engine.shutdown();
        }

        // 4) finish_continue_dispatch in Paused state:
        {
            let env = TestEnv::new("early-out-cont-paused");
            let runner = Arc::new(FakeRunner::new());
            let notifier = Arc::new(FakeNotifier::new());
            let engine = make_engine(&env, runner.clone(), notifier);

            runner.insert_session(WorkflowSessionRef {
                id: "sess-cont-pause".to_string(),
                workspace_path: "/ws/demo".to_string(),
                project_name: "demo".to_string(),
                agent_type: AgentType::Antigravity,
                status: SessionStatus::Idle,
                ..Default::default()
            });

            let r_send = runner.clone();
            runner.set_on_send_hook(Box::new(move |sid, _eng| {
                let r_extract = r_send.clone();
                let sid_owned = sid.to_string();
                r_send.set_on_post_extract_hook(Box::new(move |_extracted_sid, eng| {
                    r_extract.set_session_idle(&sid_owned, "live completed output");
                    assert!(eng.handle_session_completed(&sid_owned, BASE_TS + 2_000));
                    let rid = eng
                        .list_runs(None, None, None)
                        .unwrap()
                        .into_iter()
                        .find(|r| r.status == WorkflowRunStatus::Running)
                        .unwrap()
                        .id;
                    eng.pause_run(&rid, BASE_TS + 2_100).unwrap();
                }));
            }));

            let run = engine
                .start_run(
                    StartRunInput {
                        name: "Continue Paused Race".to_string(),
                        workspace_path: "/ws/demo".to_string(),
                        steps: vec![WorkflowStepSpec {
                            title: "Step 0".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Continue paused".to_string(),
                            session_mode: Some(WorkflowSessionMode::Existing),
                            target_session_id: "sess-cont-pause".to_string(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    BASE_TS + 1_000,
                )
                .unwrap();
            engine.wait_dispatches_for_test();

            let after = engine.get_run(&run.id).unwrap();
            assert_eq!(after.status, WorkflowRunStatus::Paused);
            assert_eq!(after.steps[0].status, WorkflowStepStatus::Completed);
            assert_eq!(after.steps[0].output_summary, "live completed output");
            engine.shutdown();
        }
    }

    #[test]
    fn early_completed_inside_dispatch_hooks_preserves_output_when_cleared_before_finish() {
        let env = TestEnv::new("early-out-hook-clear");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        let r_start = runner.clone();
        runner.set_on_start_hook(Box::new(move |sid, eng| {
            r_start.set_session_idle(sid, "live completed output");
            assert!(!eng.handle_session_completed(sid, BASE_TS + 2_000));
            r_start.clear_session_output(sid);
        }));
        let r_send = runner.clone();
        runner.set_on_send_hook(Box::new(move |sid, eng| {
            r_send.set_session_idle(sid, "live completed output");
            assert!(eng.handle_session_completed(sid, BASE_TS + 3_000));
            r_send.clear_session_output(sid);
        }));

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Hook Clear Race".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![
                        WorkflowStepSpec {
                            title: "Step 0".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "New step".to_string(),
                            session_mode: Some(WorkflowSessionMode::New),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            title: "Step 1".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "Continue step".to_string(),
                            session_mode: Some(WorkflowSessionMode::Continue),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();

        let done = engine.get_run(&run.id).unwrap();
        assert_eq!(done.status, WorkflowRunStatus::Completed);
        assert_eq!(done.steps[0].output_summary, "live completed output");
        assert_eq!(done.steps[1].output_summary, "live completed output");
        engine.shutdown();
    }

    #[test]
    fn start_run_truncates_auto_derived_name_and_sweeps_empty_attach_auto_approve() {
        let env = TestEnv::new("auto-name-sweep");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier.clone());

        runner.insert_session(WorkflowSessionRef {
            id: "sess-existing-aa".to_string(),
            workspace_path: "/ws/demo".to_string(),
            project_name: "demo".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            ..Default::default()
        });

        let too_long_explicit = "x".repeat(MAX_WORKFLOW_NAME_CHARS + 1);
        let explicit_err = engine
            .start_run(
                StartRunInput {
                    name: too_long_explicit,
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap_err();
        assert_eq!(explicit_err.code(), Some("invalid_run_name"));

        let long_title = format!("Tiêu đề dài {}", "ă".repeat(MAX_WORKFLOW_NAME_CHARS + 20));
        let run_from_title = engine
            .start_run(
                StartRunInput {
                    name: "   ".to_string(),
                    input_title: long_title,
                    workspace_path: "/ws/demo".to_string(),
                    auto_approve: Some(true),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Check existing".to_string(),
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "sess-existing-aa".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 2_000,
            )
            .unwrap();
        assert_eq!(run_from_title.name.chars().count(), MAX_WORKFLOW_NAME_CHARS);
        assert_eq!(notifier.sweeps(), 1);
        engine.wait_dispatches_for_test();

        let long_project = "proj-".to_string() + &"a".repeat(MAX_WORKFLOW_NAME_CHARS + 10);
        let run_from_proj = engine
            .start_run(
                StartRunInput {
                    name: String::new(),
                    project_name: long_project,
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 3_000,
            )
            .unwrap();
        assert_eq!(run_from_proj.name.chars().count(), MAX_WORKFLOW_NAME_CHARS);
        assert!(run_from_proj.name.starts_with("Workflow proj-"));
        engine.shutdown();
    }

    #[test]
    fn handle_session_stopped_matches_untrimmed_in_flight_session_id() {
        use std::sync::Condvar;

        let env = TestEnv::new("stopped-untrimmed-inflight");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        runner.insert_session(WorkflowSessionRef {
            id: "sess-pad".to_string(),
            workspace_path: "/ws/demo".to_string(),
            project_name: "demo".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            ..Default::default()
        });
        {
            let mut g = runner.inner.lock().unwrap();
            g.sessions.get_mut("sess-pad").unwrap().id = "  sess-pad  ".to_string();
        }

        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let gate_for_hook = gate.clone();
        runner.set_on_send_hook(Box::new(move |_sid, _eng| {
            let (lock, cvar) = &*gate_for_hook;
            let mut st = lock.lock().unwrap();
            st.0 = true;
            cvar.notify_all();
            while !st.1 {
                st = cvar.wait(st).unwrap();
            }
        }));

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Untrimmed Stop".to_string(),
                    workspace_path: "/ws/demo".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Run".to_string(),
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "sess-pad".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();

        {
            let (lock, cvar) = &*gate;
            let mut st = lock.lock().unwrap();
            while !st.0 {
                st = cvar.wait(st).unwrap();
            }
        }

        assert!(engine.handle_session_stopped("sess-pad", BASE_TS + 1_500));

        {
            let (lock, cvar) = &*gate;
            let mut st = lock.lock().unwrap();
            st.1 = true;
            cvar.notify_all();
        }
        engine.wait_dispatches_for_test();

        let after = engine.get_run(&run.id).unwrap();
        assert_eq!(after.status, WorkflowRunStatus::Paused);
        assert_eq!(after.pause_reason, PAUSE_REASON_MANUAL_STOP);
        engine.shutdown();
    }

    #[test]
    fn update_run_project_rejects_nul_bytes_and_busy_uses_runner_is_session_busy() {
        let env = TestEnv::new("nul-project-and-runner-busy");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        // `sess-runner-busy` has `is_local_busy = false` on the snapshot, while
        // `runner.is_session_busy("sess-runner-busy")` returns `true`.
        runner.insert_session(WorkflowSessionRef {
            id: "sess-runner-busy".to_string(),
            workspace_path: "/ws/demo".to_string(),
            project_name: "demo".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Running,
            is_local_busy: false,
            ..Default::default()
        });
        runner.set_busy_override("sess-runner-busy", true);

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Runner Busy Parity".to_string(),
                    attach_session_id: "sess-runner-busy".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "After turn".to_string(),
                        session_mode: Some(WorkflowSessionMode::Continue),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        assert!(run.waiting_current_turn);
        assert_eq!(run.current_step_index, -1);

        // Pause and resume while `runner.is_session_busy` is still true -> stays WaitingCurrentTurn.
        engine.pause_run(&run.id, BASE_TS + 1_100).unwrap();
        let resumed = engine
            .resume_run(&run.id, ResumeRunInput::default(), BASE_TS + 1_200)
            .unwrap();
        assert_eq!(resumed.status, WorkflowRunStatus::Running);
        assert!(resumed.waiting_current_turn);
        assert!(runner.send_calls().is_empty());

        // Turn finishes -> step 0 becomes Running, then pause/resume while busy override is true.
        runner.set_busy_override("sess-runner-busy", false);
        runner.set_session_idle("sess-runner-busy", "Initial output");
        assert!(engine.handle_session_completed("sess-runner-busy", BASE_TS + 1_300));
        engine.wait_dispatches_for_test();

        // Simulate runner reporting busy while snapshot `is_local_busy` is false on active step.
        runner.set_busy_override("sess-runner-busy", true);
        engine.pause_run(&run.id, BASE_TS + 1_400).unwrap();
        let resumed_step = engine
            .resume_run(&run.id, ResumeRunInput::default(), BASE_TS + 1_500)
            .unwrap();
        assert_eq!(resumed_step.status, WorkflowRunStatus::Running);
        assert_eq!(resumed_step.steps[0].status, WorkflowStepStatus::Running);

        // Reject NUL bytes in update_run_project `project_name` and `node_id`.
        engine.pause_run(&run.id, BASE_TS + 1_600).unwrap();
        for (proj, node) in [("bad\0proj", ""), ("", "bad\0node")] {
            let err = engine
                .update_run_project(
                    &run.id,
                    UpdateRunProjectInput {
                        workspace_path: "/ws/demo".to_string(),
                        project_name: proj.to_string(),
                        node_id: node.to_string(),
                    },
                    BASE_TS + 1_700,
                )
                .unwrap_err();
            assert_eq!(err.code(), Some("invalid_input"));
        }

        engine.shutdown();
    }

    fn upload_step_attachment(att_id: &str) -> crate::models::PromptAttachment {
        crate::models::PromptAttachment {
            id: att_id.to_string(),
            kind: crate::attachments::ATTACHMENT_KIND_UPLOAD.to_string(),
            name: "file.txt".to_string(),
            ..Default::default()
        }
    }

    fn workspace_step_attachment(rel_path: &str) -> crate::models::PromptAttachment {
        crate::models::PromptAttachment {
            kind: crate::attachments::ATTACHMENT_KIND_WORKSPACE.to_string(),
            rel_path: rel_path.to_string(),
            ..Default::default()
        }
    }

    fn attachment_record(
        store: &SettingsStore,
        att_id: &str,
    ) -> Option<crate::attachments::AttachmentRecord> {
        crate::attachments::get_attachment_record(store, att_id).unwrap()
    }

    #[test]
    fn workflow_step_attachments_dispatch_bind_and_cleanup_respects_live_sessions() {
        let env = TestEnv::new("step-attach-dispatch");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        let up1 =
            crate::attachments::save_uploaded_attachment(&env.store, "one.txt", b"one", BASE_TS)
                .unwrap();
        let up2 =
            crate::attachments::save_uploaded_attachment(&env.store, "two.txt", b"two", BASE_TS)
                .unwrap();
        let id1 = up1.attachment.id.clone();
        let id2 = up2.attachment.id.clone();

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Attach Dispatch".into(),
                    workspace_path: "/ws/demo".into(),
                    steps: vec![
                        WorkflowStepSpec {
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "first".into(),
                            attachments: vec![upload_step_attachment(&id1)],
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: String::new(), // attachment-only step
                            session_mode: Some(WorkflowSessionMode::Continue),
                            attachments: vec![upload_step_attachment(&id2)],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();

        // Both uploads bound to the run atomically at start_run.
        for id in [&id1, &id2] {
            let rec = attachment_record(&env.store, id).expect("record exists");
            assert_eq!(rec.workflow_run_id, run.id);
            assert_eq!(rec.status, crate::attachments::AttachmentStatus::Bound);
        }

        // Step 0 dispatched via start_new_session carrying attachments + run id.
        let start_calls = runner.start_calls();
        assert_eq!(start_calls.len(), 1);
        assert_eq!(start_calls[0].workflow_run_id, run.id);
        assert_eq!(start_calls[0].attachments.len(), 1);
        assert_eq!(start_calls[0].attachments[0].id, id1);
        let sid = start_calls[0].created_session_id.clone();

        // Complete step 0 -> step 1 (attachment-only, Continue) dispatches via send_prompt.
        runner.set_session_idle(&sid, "step0 done");
        assert!(engine.handle_session_completed(&sid, BASE_TS + 2_000));
        engine.wait_dispatches_for_test();

        let send_calls = runner.send_calls();
        assert_eq!(send_calls.len(), 1);
        assert_eq!(send_calls[0].session_id, sid);
        assert_eq!(send_calls[0].workflow_run_id, run.id);
        assert_eq!(send_calls[0].attachments.len(), 1);
        assert_eq!(send_calls[0].attachments[0].id, id2);

        // Simulate server-side session binding for id2 only.
        crate::attachments::attach_workflow_uploads_to_session(
            &env.store,
            &run.id,
            &sid,
            std::slice::from_ref(&id2),
        )
        .unwrap();
        crate::attachments::record_message_attachment_binding(
            &env.store,
            crate::attachments::MessageAttachmentBinding {
                session_id: sid.clone(),
                clean_content: String::new(),
                dispatched_content: String::new(),
                baseline_user_count: 0,
                attachments: vec![upload_step_attachment(&id2)],
                created_at_ms: BASE_TS + 2_100,
                ..Default::default()
            },
        )
        .unwrap();

        // Cancel -> unbound id1 deleted; id2 kept (live session reference).
        engine
            .cancel_run(&run.id, CancelRunInput::default(), BASE_TS + 3_000)
            .unwrap();
        assert!(attachment_record(&env.store, &id1).is_none());
        assert!(!env.store.attachments_dir().join(&id1).exists());
        let kept = attachment_record(&env.store, &id2).expect("id2 kept");
        assert_eq!(kept.workflow_run_id, run.id);
        assert_eq!(kept.session_id, sid);

        // delete_run on terminal run keeps live-session-referenced upload too.
        engine.delete_run(&run.id, BASE_TS + 4_000).unwrap();
        assert!(attachment_record(&env.store, &id2).is_some());

        engine.shutdown();
    }

    #[test]
    fn update_run_steps_binds_new_uploads_and_deletes_dropped_ones() {
        let env = TestEnv::new("update-steps-attach");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        let up =
            crate::attachments::save_uploaded_attachment(&env.store, "step.txt", b"s", BASE_TS)
                .unwrap();
        let att_id = up.attachment.id.clone();

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Editable Attach".into(),
                    workspace_path: "/ws/demo".into(),
                    steps: vec![
                        WorkflowStepSpec {
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "step0".into(),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "step1".into(),
                            session_mode: Some(WorkflowSessionMode::Continue),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();
        let sid = runner.start_calls()[0].created_session_id.clone();
        runner.set_session_idle(&sid, "done0");
        assert!(engine.handle_session_completed(&sid, BASE_TS + 2_000));
        engine.wait_dispatches_for_test();
        engine.pause_run(&run.id, BASE_TS + 2_500).unwrap();

        // Append an attachment-bearing step -> upload binds to the run.
        let updated = engine
            .update_run_steps(
                &run.id,
                vec![WorkflowStepSpec {
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: String::new(),
                    attachments: vec![upload_step_attachment(&att_id)],
                    ..Default::default()
                }],
                BASE_TS + 3_000,
            )
            .unwrap();
        assert_eq!(updated.steps.len(), 3);
        let rec = attachment_record(&env.store, &att_id).expect("record exists");
        assert_eq!(rec.workflow_run_id, run.id);
        assert_eq!(rec.status, crate::attachments::AttachmentStatus::Bound);

        // Replace the editable tail without the upload -> record is cleaned up.
        let updated2 = engine
            .update_run_steps(
                &run.id,
                vec![WorkflowStepSpec {
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "plain tail".into(),
                    ..Default::default()
                }],
                BASE_TS + 4_000,
            )
            .unwrap();
        assert_eq!(updated2.steps.len(), 3);
        assert!(attachment_record(&env.store, &att_id).is_none());
        assert!(!env.store.attachments_dir().join(&att_id).exists());

        engine.shutdown();
    }

    #[test]
    fn update_run_steps_rejects_non_editable_run_and_foreign_bound_upload() {
        let env = TestEnv::new("update-steps-guards");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        let up = crate::attachments::save_uploaded_attachment(&env.store, "g.txt", b"g", BASE_TS)
            .unwrap();
        let att_id = up.attachment.id.clone();

        // Run 1 binds the upload.
        let run1 = engine
            .start_run(
                StartRunInput {
                    name: "Owner".into(),
                    workspace_path: "/ws/demo".into(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "hold".into(),
                        attachments: vec![upload_step_attachment(&att_id)],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();

        // Run 2 referencing the same upload fails with attachment_bound and
        // persists no run row.
        let err = engine
            .start_run(
                StartRunInput {
                    name: "Thief".into(),
                    workspace_path: "/ws/demo".into(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "steal".into(),
                        attachments: vec![upload_step_attachment(&att_id)],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 2_000,
            )
            .unwrap_err();
        assert_eq!(err.code(), Some("attachment_bound"));
        let runs = engine.list_runs(None, None, None).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, run1.id);

        // Complete run1 -> terminal; update_run_steps must reject.
        let sid = runner.start_calls()[0].created_session_id.clone();
        runner.set_session_idle(&sid, "done");
        assert!(engine.handle_session_completed(&sid, BASE_TS + 3_000));
        engine.wait_dispatches_for_test();
        let finished = engine.get_run(&run1.id).unwrap();
        assert_eq!(finished.status, WorkflowRunStatus::Completed);
        let err = engine
            .update_run_steps(
                &run1.id,
                vec![WorkflowStepSpec {
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "late edit".into(),
                    ..Default::default()
                }],
                BASE_TS + 4_000,
            )
            .unwrap_err();
        assert_eq!(err.code(), Some("invalid_transition"));

        engine.shutdown();
    }

    #[test]
    fn reconcile_on_startup_pauses_stale_run_without_deleting_attachments() {
        let env = TestEnv::new("reconcile-attach");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        let up =
            crate::attachments::save_uploaded_attachment(&env.store, "keep.txt", b"k", BASE_TS)
                .unwrap();
        let att_id = up.attachment.id.clone();

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Stale Attach".into(),
                    workspace_path: "/ws/demo".into(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "work".into(),
                        attachments: vec![upload_step_attachment(&att_id)],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();

        // Session goes idle without completing the turn -> run is stale.
        let sid = runner.start_calls()[0].created_session_id.clone();
        runner.set_session_idle(&sid, "partial");

        engine.reconcile_on_startup();

        let paused = engine.get_run(&run.id).unwrap();
        assert_eq!(paused.status, WorkflowRunStatus::Paused);
        let rec = attachment_record(&env.store, &att_id).expect("record kept");
        assert_eq!(rec.workflow_run_id, run.id);
        assert_eq!(rec.status, crate::attachments::AttachmentStatus::Bound);

        engine.shutdown();
    }

    fn insert_idle_session(runner: &FakeRunner, id: &str, workspace_path: &str) {
        runner.insert_session(WorkflowSessionRef {
            id: id.to_string(),
            workspace_path: workspace_path.to_string(),
            project_name: path_basename(workspace_path),
            title: id.to_string(),
            summary: String::new(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            is_local_busy: false,
            is_external_busy: false,
            has_queued_prompts: false,
            parent_session_id: String::new(),
            group_id: String::new(),
        });
    }

    fn existing_step_with_workspace_attachment(
        target_session_id: &str,
        rel_path: &str,
    ) -> WorkflowStepSpec {
        WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "review the attached file".into(),
            session_mode: Some(WorkflowSessionMode::Existing),
            target_session_id: target_session_id.to_string(),
            attachments: vec![workspace_step_attachment(rel_path)],
            ..Default::default()
        }
    }

    #[test]
    fn workflow_existing_step_workspace_attachment_resolves_against_target_workspace() {
        let env = TestEnv::new("cross-ws-attach");
        let runner = Arc::new(FakeRunner::new());
        runner.set_resolve_step_attachments(true);
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        // W1 = run workspace, W2 = target session workspace. The referenced
        // file exists ONLY under W2, so resolution can only succeed via W2.
        let w1 = env.dir.join("w1");
        let w2 = env.dir.join("w2");
        std::fs::create_dir_all(w2.join("docs")).unwrap();
        std::fs::write(w2.join("docs/spec.md"), "spec-from-w2").unwrap();
        std::fs::create_dir_all(&w1).unwrap();
        let w1_str = w1.to_string_lossy().into_owned();
        let w2_str = w2.to_string_lossy().into_owned();

        insert_idle_session(&runner, "s-ext", &w2_str);

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Cross WS".into(),
                    workspace_path: w1_str.clone(),
                    steps: vec![existing_step_with_workspace_attachment(
                        "s-ext",
                        "docs/spec.md",
                    )],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();

        // Attachment validation ran against W2 (target session ws), not W1.
        let calls = runner.attachment_validate_calls();
        assert!(
            calls.iter().any(|(ws, _)| ws == &w2_str),
            "expected validation against {w2_str}, got {calls:?}"
        );
        assert!(
            !calls.iter().any(|(ws, _)| ws == &w1_str),
            "validation must not use run workspace {w1_str}: {calls:?}"
        );

        // Dispatch continued into s-ext carrying the target session workspace.
        let send = runner.send_calls();
        assert_eq!(send.len(), 1);
        assert_eq!(send[0].session_id, "s-ext");
        assert_eq!(send[0].workspace_path, w2_str);
        assert_eq!(send[0].workflow_run_id, run.id);
        assert_eq!(send[0].attachments.len(), 1);
        assert_eq!(send[0].attachments[0].rel_path, "docs/spec.md");

        engine.shutdown();
    }

    #[test]
    fn workflow_existing_step_workspace_attachment_missing_file_fails_cleanly() {
        let env = TestEnv::new("cross-ws-attach-missing");
        let runner = Arc::new(FakeRunner::new());
        runner.set_resolve_step_attachments(true);
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        // File exists only under W1 (run workspace) — a stale @mention left
        // over from before the session moved projects. Resolution against the
        // target session workspace W2 must fail instead of silently using W1.
        let w1 = env.dir.join("w1");
        let w2 = env.dir.join("w2");
        std::fs::create_dir_all(w1.join("docs")).unwrap();
        std::fs::write(w1.join("docs/spec.md"), "spec-from-w1").unwrap();
        std::fs::create_dir_all(&w2).unwrap();
        let w1_str = w1.to_string_lossy().into_owned();
        let w2_str = w2.to_string_lossy().into_owned();

        insert_idle_session(&runner, "s-ext", &w2_str);

        let err = engine
            .start_run(
                StartRunInput {
                    name: "Cross WS Missing".into(),
                    workspace_path: w1_str.clone(),
                    steps: vec![existing_step_with_workspace_attachment(
                        "s-ext",
                        "docs/spec.md",
                    )],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap_err();
        assert_eq!(err.code(), Some("attachment_not_found"));

        // Validation targeted W2 and nothing was persisted or dispatched.
        let calls = runner.attachment_validate_calls();
        assert!(
            calls.iter().any(|(ws, _)| ws == &w2_str),
            "expected validation against {w2_str}, got {calls:?}"
        );
        assert!(engine.list_runs(None, None, None).unwrap().is_empty());
        assert!(runner.send_calls().is_empty());
        assert!(runner.start_calls().is_empty());

        engine.shutdown();
    }

    #[test]
    fn set_node_id_updates_newly_started_runs_and_falls_back_on_blank() {
        let env = TestEnv::new("wf-set-node-id");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner, notifier);

        let ws = env.dir.join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.to_string_lossy().into_owned();

        engine.set_node_id("  studio-mac  ".to_string());
        let run1 = engine
            .start_run(
                StartRunInput {
                    name: "Run 1".into(),
                    workspace_path: ws_str.clone(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        assert_eq!(run1.node_id, "studio-mac");

        engine.set_node_id("   ".to_string());
        let run2 = engine
            .start_run(
                StartRunInput {
                    name: "Run 2".into(),
                    workspace_path: ws_str,
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 2_000,
            )
            .unwrap();
        assert_eq!(run2.node_id, DEFAULT_WORKFLOW_NODE_ID);

        engine.shutdown();
    }

    #[test]
    fn finish_new_session_dispatch_sweeps_auto_approve_when_enabled_in_flight() {
        let env = TestEnv::new("wf-new-session-auto-approve-sweep");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, Arc::clone(&runner), Arc::clone(&notifier));

        let ws = env.dir.join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.to_string_lossy().into_owned();

        let (hook_tx, hook_rx) = std::sync::mpsc::channel::<String>();
        let (rid_tx, rid_rx) = std::sync::mpsc::channel::<String>();
        let rid_rx = Arc::new(Mutex::new(rid_rx));
        runner.set_on_start_hook(Box::new(move |sid, eng| {
            let rid = rid_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .expect("run id should be sent");
            let _ = eng.set_run_auto_approve(&rid, true, BASE_TS + 1_500);
            let _ = hook_tx.send(sid.to_string());
        }));

        let run = engine
            .start_run(
                StartRunInput {
                    name: "In-flight Auto Approve".into(),
                    workspace_path: ws_str,
                    auto_approve: Some(false),
                    steps: vec![WorkflowStepSpec {
                        title: "Step 0".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        session_mode: Some(WorkflowSessionMode::New),
                        prompt: "Spawn subagent".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        rid_tx.send(run.id.clone()).unwrap();

        // Wait for start_new_session hook to enable auto_approve before finish_new_session_dispatch binds sid.
        let sid = hook_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("on_start_hook should fire");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let current = engine.get_run(&run.id).unwrap();
            // Wait until both the DB bind and the subsequent in-memory rebuild + sweep finish.
            if current.current_session_id == sid
                && engine.auto_approve_session_snapshot().contains(&sid)
                && notifier.sweeps() >= 2
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                assert_eq!(
                    current.current_session_id, sid,
                    "expected new session id bound, got {current:?}"
                );
                assert!(
                    engine.auto_approve_session_snapshot().contains(&sid),
                    "expected session {sid} in auto-approve snapshot"
                );
                // Sweep 1 ran inside set_run_auto_approve before `sid` was bound;
                // Sweep 2 must run after finish_new_session_dispatch binds `sid`.
                assert!(
                    notifier.sweeps() >= 2,
                    "expected a post-bind auto-approve sweep, got {}",
                    notifier.sweeps()
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        engine.shutdown();
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum HookCall {
        UpdateTaskStatus {
            feature_id: String,
            task_id: String,
            target_status: String,
            run_id: String,
            now_ms: i64,
        },
        StepStarted {
            feature_id: String,
            task_id: String,
            run_id: String,
            now_ms: i64,
        },
        StepSessionLinked {
            feature_id: String,
            task_id: String,
            run_id: String,
            is_planning: bool,
            session_id: String,
            now_ms: i64,
        },
        StepCompleted {
            feature_id: String,
            task_id: String,
            run_id: String,
            is_planning: bool,
            output_summary: String,
            now_ms: i64,
        },
        StepFailed {
            feature_id: String,
            task_id: String,
            run_id: String,
            is_planning: bool,
            error_message: String,
            now_ms: i64,
        },
        RunTerminal {
            feature_id: String,
            run_id: String,
            is_planning: bool,
            status: WorkflowRunStatus,
            now_ms: i64,
        },
        SpecDraftCompleted {
            feature_id: String,
            run_id: String,
            output_summary: String,
            now_ms: i64,
        },
        SpecDraftFailed {
            feature_id: String,
            run_id: String,
            error_message: String,
            now_ms: i64,
        },
        SpecDraftTerminal {
            feature_id: String,
            run_id: String,
            status: WorkflowRunStatus,
            now_ms: i64,
        },
    }

    #[derive(Default)]
    struct FakeTaskHookState {
        calls: Vec<HookCall>,
        update_results: VecDeque<Result<bool, WorkflowError>>,
        default_update_result: Option<bool>,
        engine: Option<WorkflowEngine>,
        reentrant_ok_count: usize,
    }

    #[derive(Clone, Default)]
    struct FakeTaskHook {
        inner: Arc<Mutex<FakeTaskHookState>>,
    }

    impl FakeTaskHook {
        fn new(default_update_result: bool) -> Self {
            Self {
                inner: Arc::new(Mutex::new(FakeTaskHookState {
                    default_update_result: Some(default_update_result),
                    ..Default::default()
                })),
            }
        }

        fn set_engine(&self, engine: WorkflowEngine) {
            self.inner.lock().unwrap().engine = Some(engine);
        }

        fn push_update_result(&self, res: Result<bool, WorkflowError>) {
            self.inner.lock().unwrap().update_results.push_back(res);
        }

        fn calls(&self) -> Vec<HookCall> {
            self.inner.lock().unwrap().calls.clone()
        }

        fn reentrant_ok_count(&self) -> usize {
            self.inner.lock().unwrap().reentrant_ok_count
        }

        fn probe_engine_unlocked(&self) {
            let engine_opt = self.inner.lock().unwrap().engine.clone();
            if let Some(engine) = engine_opt {
                // Acquires WorkflowEngine::mu indirectly via state check / list_runs
                // (Wait: list_runs reads store, has_active_run_for_session acquires mu).
                let _ = engine.list_runs(None, None, None).unwrap();
                let _ = engine.has_active_run_for_session("probe-session");
                self.inner.lock().unwrap().reentrant_ok_count += 1;
            }
        }
    }

    impl WorkflowTaskHook for FakeTaskHook {
        fn on_update_task_status(
            &self,
            feature_id: &str,
            task_id: &str,
            target_status: &str,
            run_id: &str,
            now_ms: i64,
        ) -> Result<bool, WorkflowError> {
            self.probe_engine_unlocked();
            let mut g = self.inner.lock().unwrap();
            g.calls.push(HookCall::UpdateTaskStatus {
                feature_id: feature_id.to_string(),
                task_id: task_id.to_string(),
                target_status: target_status.to_string(),
                run_id: run_id.to_string(),
                now_ms,
            });
            if let Some(res) = g.update_results.pop_front() {
                res
            } else {
                Ok(g.default_update_result.unwrap_or(false))
            }
        }

        fn on_step_started(&self, feature_id: &str, task_id: &str, run_id: &str, now_ms: i64) {
            self.probe_engine_unlocked();
            self.inner
                .lock()
                .unwrap()
                .calls
                .push(HookCall::StepStarted {
                    feature_id: feature_id.to_string(),
                    task_id: task_id.to_string(),
                    run_id: run_id.to_string(),
                    now_ms,
                });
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
            self.probe_engine_unlocked();
            self.inner
                .lock()
                .unwrap()
                .calls
                .push(HookCall::StepSessionLinked {
                    feature_id: feature_id.to_string(),
                    task_id: task_id.to_string(),
                    run_id: run_id.to_string(),
                    is_planning,
                    session_id: session_id.to_string(),
                    now_ms,
                });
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
            self.probe_engine_unlocked();
            self.inner
                .lock()
                .unwrap()
                .calls
                .push(HookCall::StepCompleted {
                    feature_id: feature_id.to_string(),
                    task_id: task_id.to_string(),
                    run_id: run_id.to_string(),
                    is_planning,
                    output_summary: output_summary.to_string(),
                    now_ms,
                });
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
            self.probe_engine_unlocked();
            self.inner.lock().unwrap().calls.push(HookCall::StepFailed {
                feature_id: feature_id.to_string(),
                task_id: task_id.to_string(),
                run_id: run_id.to_string(),
                is_planning,
                error_message: error_message.to_string(),
                now_ms,
            });
        }

        fn on_run_terminal(
            &self,
            feature_id: &str,
            run_id: &str,
            is_planning: bool,
            status: WorkflowRunStatus,
            now_ms: i64,
        ) {
            self.probe_engine_unlocked();
            self.inner
                .lock()
                .unwrap()
                .calls
                .push(HookCall::RunTerminal {
                    feature_id: feature_id.to_string(),
                    run_id: run_id.to_string(),
                    is_planning,
                    status,
                    now_ms,
                });
        }

        fn on_spec_draft_completed(
            &self,
            feature_id: &str,
            run_id: &str,
            output_summary: &str,
            now_ms: i64,
        ) {
            self.probe_engine_unlocked();
            self.inner
                .lock()
                .unwrap()
                .calls
                .push(HookCall::SpecDraftCompleted {
                    feature_id: feature_id.to_string(),
                    run_id: run_id.to_string(),
                    output_summary: output_summary.to_string(),
                    now_ms,
                });
        }

        fn on_spec_draft_failed(
            &self,
            feature_id: &str,
            run_id: &str,
            error_message: &str,
            now_ms: i64,
        ) {
            self.probe_engine_unlocked();
            self.inner
                .lock()
                .unwrap()
                .calls
                .push(HookCall::SpecDraftFailed {
                    feature_id: feature_id.to_string(),
                    run_id: run_id.to_string(),
                    error_message: error_message.to_string(),
                    now_ms,
                });
        }

        fn on_spec_draft_terminal(
            &self,
            feature_id: &str,
            run_id: &str,
            status: WorkflowRunStatus,
            now_ms: i64,
        ) {
            self.probe_engine_unlocked();
            self.inner
                .lock()
                .unwrap()
                .calls
                .push(HookCall::SpecDraftTerminal {
                    feature_id: feature_id.to_string(),
                    run_id: run_id.to_string(),
                    status,
                    now_ms,
                });
        }
    }

    #[test]
    fn update_task_status_invokes_hook_outside_mu_and_marks_completed_when_true() {
        let env = TestEnv::new("task-hook-true");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner, notifier);
        let hook = Arc::new(FakeTaskHook::new(true));
        hook.set_engine(engine.clone());
        engine.set_task_hook(hook.clone());

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Feature Status Update".into(),
                    workspace_path: "/ws/demo".into(),
                    feature_id: "feat-10".into(),
                    is_feature_planning: false,
                    steps: vec![WorkflowStepSpec {
                        id: "st-status".into(),
                        title: "Mark review".into(),
                        kind: WorkflowStepKind::UpdateTaskStatus,
                        task_id: "task-7".into(),
                        target_status: "review".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();

        assert_eq!(run.feature_id, "feat-10");
        assert!(!run.is_feature_planning);
        assert_eq!(run.status, WorkflowRunStatus::Completed);
        assert_eq!(run.steps[0].status, WorkflowStepStatus::Completed);
        assert!(run.steps[0].note.is_empty());
        assert_eq!(hook.reentrant_ok_count(), 2);
        assert_eq!(
            hook.calls(),
            vec![
                HookCall::UpdateTaskStatus {
                    feature_id: "feat-10".into(),
                    task_id: "task-7".into(),
                    target_status: "review".into(),
                    run_id: run.id.clone(),
                    now_ms: BASE_TS + 1_000,
                },
                HookCall::RunTerminal {
                    feature_id: "feat-10".into(),
                    run_id: run.id,
                    is_planning: false,
                    status: WorkflowRunStatus::Completed,
                    now_ms: BASE_TS + 1_000,
                },
            ]
        );
        engine.shutdown();
    }

    #[test]
    fn update_task_status_skips_when_hook_returns_false_or_unset() {
        let env = TestEnv::new("task-hook-false");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner, notifier);

        // 1. Unset hook -> Skipped with legacy note.
        let run_unset = engine
            .start_run(
                StartRunInput {
                    name: "Unset Hook".into(),
                    workspace_path: "/ws/demo".into(),
                    steps: vec![WorkflowStepSpec {
                        id: "st-unset".into(),
                        kind: WorkflowStepKind::UpdateTaskStatus,
                        target_status: "done".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        assert_eq!(run_unset.status, WorkflowRunStatus::Completed);
        assert_eq!(run_unset.steps[0].status, WorkflowStepStatus::Skipped);
        assert_eq!(run_unset.steps[0].note, "No linked Task");

        // 2. Hook returns Ok(false) -> Skipped with legacy note.
        let hook = Arc::new(FakeTaskHook::new(false));
        hook.set_engine(engine.clone());
        engine.set_task_hook(hook.clone());
        let run_false = engine
            .start_run(
                StartRunInput {
                    name: "False Hook".into(),
                    workspace_path: "/ws/demo".into(),
                    feature_id: "feat-99".into(),
                    steps: vec![WorkflowStepSpec {
                        id: "st-false".into(),
                        kind: WorkflowStepKind::UpdateTaskStatus,
                        task_id: "task-missing".into(),
                        target_status: "failed".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 2_000,
            )
            .unwrap();
        assert_eq!(run_false.status, WorkflowRunStatus::Completed);
        assert_eq!(run_false.steps[0].status, WorkflowStepStatus::Skipped);
        assert_eq!(run_false.steps[0].note, "No linked Task");
        assert!(hook.reentrant_ok_count() >= 1);
        engine.shutdown();
    }

    #[test]
    fn update_task_status_fails_step_and_run_when_hook_returns_err() {
        let env = TestEnv::new("task-hook-err");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner, notifier.clone());
        let hook = Arc::new(FakeTaskHook::new(false));
        hook.set_engine(engine.clone());
        hook.push_update_result(Err(WorkflowError::InvalidTransition {
            code: "invalid_task_transition",
            message: "Cannot move task to done".into(),
        }));
        engine.set_task_hook(hook.clone());

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Hook Err".into(),
                    workspace_path: "/ws/demo".into(),
                    feature_id: "feat-err".into(),
                    steps: vec![WorkflowStepSpec {
                        id: "st-err".into(),
                        kind: WorkflowStepKind::UpdateTaskStatus,
                        task_id: "task-err".into(),
                        target_status: "done".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();

        assert_eq!(run.status, WorkflowRunStatus::Failed);
        assert_eq!(run.steps[0].status, WorkflowStepStatus::Failed);
        assert_eq!(run.error_message, "Cannot move task to done");
        let pushes = notifier.pushes();
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].url, "/#/features?feature=feat-err");
        assert_eq!(
            hook.calls(),
            vec![
                HookCall::UpdateTaskStatus {
                    feature_id: "feat-err".into(),
                    task_id: "task-err".into(),
                    target_status: "done".into(),
                    run_id: run.id.clone(),
                    now_ms: BASE_TS + 1_000,
                },
                HookCall::StepFailed {
                    feature_id: "feat-err".into(),
                    task_id: "task-err".into(),
                    run_id: run.id.clone(),
                    is_planning: false,
                    error_message: "Cannot move task to done".into(),
                    now_ms: BASE_TS + 1_000,
                },
                HookCall::RunTerminal {
                    feature_id: "feat-err".into(),
                    run_id: run.id,
                    is_planning: false,
                    status: WorkflowRunStatus::Failed,
                    now_ms: BASE_TS + 1_000,
                },
            ]
        );
        engine.shutdown();
    }

    #[test]
    fn workflow_engine_dispatches_non_antigravity_agent() {
        let env = TestEnv::new("multi-agent");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        let agents = [
            AgentType::Codex,
            AgentType::OpenCode,
            AgentType::Cline,
            AgentType::Cursor,
            AgentType::Devin,
        ];
        for (i, agent) in agents.iter().enumerate() {
            let tpl = engine
                .create_template(
                    TemplateInput {
                        name: format!("Template {}", agent.as_str()),
                        default_agent: Some(agent.clone()),
                        steps: vec![WorkflowStepSpec {
                            title: "Run".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            session_mode: Some(WorkflowSessionMode::New),
                            agent_type: Some(agent.clone()),
                            prompt: "Do task".into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    BASE_TS + (i as i64) * 100,
                )
                .unwrap();

            let run = engine
                .start_run(
                    StartRunInput {
                        name: format!("Run {}", agent.as_str()),
                        template_id: tpl.id,
                        workspace_path: "/ws/demo".into(),
                        default_agent: Some(agent.clone()),
                        ..Default::default()
                    },
                    BASE_TS + (i as i64) * 100 + 10,
                )
                .unwrap();
            engine.wait_dispatches_for_test();
            assert_eq!(run.default_agent, *agent);
        }

        let started_agents: Vec<AgentType> = runner
            .start_calls()
            .into_iter()
            .map(|c| c.agent_type)
            .collect();
        assert_eq!(started_agents, agents.to_vec());
        engine.shutdown();
    }

    #[test]
    fn workflow_cancel_emits_on_run_terminal_cancelled_outside_lock() {
        let env = TestEnv::new("cancel-hook");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner, notifier);
        let hook = Arc::new(FakeTaskHook::new(false));
        hook.set_engine(engine.clone());
        engine.set_task_hook(hook.clone());

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Cancel Me".into(),
                    workspace_path: "/ws/demo".into(),
                    feature_id: "feat-cancel".into(),
                    is_feature_planning: true,
                    steps: vec![WorkflowStepSpec {
                        id: "cp".into(),
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        assert_eq!(run.status, WorkflowRunStatus::WaitingCheckpoint);

        let cancelled = engine
            .cancel_run(&run.id, CancelRunInput::default(), BASE_TS + 2_000)
            .unwrap();
        assert_eq!(cancelled.status, WorkflowRunStatus::Cancelled);
        assert_eq!(
            hook.calls(),
            vec![HookCall::RunTerminal {
                feature_id: "feat-cancel".into(),
                run_id: run.id.clone(),
                is_planning: true,
                status: WorkflowRunStatus::Cancelled,
                now_ms: BASE_TS + 2_000,
            }]
        );
        assert!(hook.reentrant_ok_count() >= 1);

        // Checkpoint cancel decision also emits RunTerminal(Cancelled).
        let run2 = engine
            .start_run(
                StartRunInput {
                    name: "CP Cancel".into(),
                    workspace_path: "/ws/demo".into(),
                    feature_id: "feat-cp-cancel".into(),
                    is_feature_planning: false,
                    steps: vec![WorkflowStepSpec {
                        id: "cp2".into(),
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 3_000,
            )
            .unwrap();
        engine
            .decide_checkpoint(
                &run2.id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Cancel,
                    ..Default::default()
                },
                BASE_TS + 4_000,
            )
            .unwrap();
        assert_eq!(
            hook.calls().last().cloned(),
            Some(HookCall::RunTerminal {
                feature_id: "feat-cp-cancel".into(),
                run_id: run2.id,
                is_planning: false,
                status: WorkflowRunStatus::Cancelled,
                now_ms: BASE_TS + 4_000,
            })
        );
        engine.shutdown();
    }

    #[test]
    fn workflow_task_hook_emits_lifecycle_events_in_causal_order_outside_lock() {
        let env = TestEnv::new("lifecycle-order");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);
        let hook = Arc::new(FakeTaskHook::new(true));
        hook.set_engine(engine.clone());
        engine.set_task_hook(hook.clone());

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Feature Pipeline".into(),
                    workspace_path: "/ws/demo".into(),
                    feature_id: "feat-42".into(),
                    is_feature_planning: false,
                    steps: vec![
                        WorkflowStepSpec {
                            id: "s0".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            session_mode: Some(WorkflowSessionMode::New),
                            task_id: "task-1".into(),
                            prompt: "Implement".into(),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "s1".into(),
                            kind: WorkflowStepKind::UpdateTaskStatus,
                            task_id: "task-1".into(),
                            target_status: "review".into(),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "s2".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            session_mode: Some(WorkflowSessionMode::Continue),
                            task_id: "task-2".into(),
                            prompt: "Review {{prev_output}}".into(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();
        let sid = runner.start_calls()[0].created_session_id.clone();

        runner.set_session_idle(&sid, "Step 0 output");
        assert!(engine.handle_session_completed(&sid, BASE_TS + 2_000));
        engine.wait_dispatches_for_test();

        runner.set_session_idle(&sid, "Step 2 output");
        assert!(engine.handle_session_completed(&sid, BASE_TS + 3_000));

        let calls = hook.calls();
        assert_eq!(calls.len(), 8, "unexpected hook call sequence: {calls:?}");
        assert!(matches!(
            &calls[0],
            HookCall::StepStarted { feature_id, task_id, run_id, .. }
            if feature_id == "feat-42" && task_id == "task-1" && run_id == &run.id
        ));
        assert!(matches!(
            &calls[1],
            HookCall::StepSessionLinked { feature_id, task_id, is_planning: false, session_id, .. }
            if feature_id == "feat-42" && task_id == "task-1" && session_id == &sid
        ));
        assert!(matches!(
            &calls[2],
            HookCall::StepCompleted { feature_id, task_id, is_planning: false, output_summary, .. }
            if feature_id == "feat-42" && task_id == "task-1" && output_summary == "Step 0 output"
        ));
        assert!(matches!(
            &calls[3],
            HookCall::UpdateTaskStatus { feature_id, task_id, target_status, .. }
            if feature_id == "feat-42" && task_id == "task-1" && target_status == "review"
        ));
        assert!(matches!(
            &calls[4],
            HookCall::StepStarted { feature_id, task_id, run_id, .. }
            if feature_id == "feat-42" && task_id == "task-2" && run_id == &run.id
        ));
        assert!(matches!(
            &calls[5],
            HookCall::StepSessionLinked { feature_id, task_id, is_planning: false, session_id, .. }
            if feature_id == "feat-42" && task_id == "task-2" && session_id == &sid
        ));
        assert!(matches!(
            &calls[6],
            HookCall::StepCompleted { feature_id, task_id, is_planning: false, output_summary, .. }
            if feature_id == "feat-42" && task_id == "task-2" && output_summary == "Step 2 output"
        ));
        assert!(matches!(
            &calls[7],
            HookCall::RunTerminal { feature_id, run_id, is_planning: false, status: WorkflowRunStatus::Completed, .. }
            if feature_id == "feat-42" && run_id == &run.id
        ));
        assert_eq!(hook.reentrant_ok_count(), 8);
        engine.shutdown();
    }

    #[test]
    fn workflow_push_alerts_route_to_feature_url_when_feature_id_set() {
        let mut run = WorkflowRun {
            id: "wfr-url-1".into(),
            name: "Feature Run".into(),
            project_name: "demo".into(),
            feature_id: "feat/1 2".into(),
            current_session_id: "sess-1".into(),
            pause_reason: "Paused".into(),
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "cp-1".into(),
                    title: "Approve".into(),
                    kind: WorkflowStepKind::Checkpoint,
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        };

        let expected_feature_url = "/#/features?feature=feat%2F1%202";
        assert_eq!(
            build_checkpoint_push_alert(&run, 0).url,
            expected_feature_url
        );
        assert_eq!(build_completed_push_alert(&run).url, expected_feature_url);
        assert_eq!(
            build_error_push_alert(&run, "boom").url,
            expected_feature_url
        );
        assert_eq!(build_pause_push_alert(&run).url, expected_feature_url);

        run.feature_id = "   ".into();
        let expected_session_url = "/#/session/sess-1";
        assert_eq!(
            build_checkpoint_push_alert(&run, 0).url,
            expected_session_url
        );
        assert_eq!(build_completed_push_alert(&run).url, expected_session_url);
        assert_eq!(
            build_error_push_alert(&run, "boom").url,
            expected_session_url
        );
        assert_eq!(build_pause_push_alert(&run).url, expected_session_url);

        run.current_session_id.clear();
        let expected_run_url = "/#/workflows?tab=runs&run=wfr-url-1";
        assert_eq!(build_checkpoint_push_alert(&run, 0).url, expected_run_url);
        assert_eq!(build_completed_push_alert(&run).url, expected_run_url);
        assert_eq!(build_error_push_alert(&run, "boom").url, expected_run_url);
        assert_eq!(build_pause_push_alert(&run).url, expected_run_url);
    }

    #[test]
    fn workflow_push_alerts_carry_typed_kind_and_target_fields() {
        let run = WorkflowRun {
            id: "wfr-alert-7".into(),
            name: "Ship notifications".into(),
            project_name: "agent-desk".into(),
            feature_id: "feat-alert".into(),
            current_session_id: "sess-alert".into(),
            pause_reason: "Paused".into(),
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "cp-1".into(),
                    title: "Approve".into(),
                    kind: WorkflowStepKind::Checkpoint,
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        };

        let checkpoint = build_checkpoint_push_alert(&run, 0);
        let completed = build_completed_push_alert(&run);
        let error = build_error_push_alert(&run, "boom");
        let paused = build_pause_push_alert(&run);

        for (alert, expected_kind) in [
            (&checkpoint, WorkflowPushAlertKind::Checkpoint),
            (&completed, WorkflowPushAlertKind::Completed),
            (&error, WorkflowPushAlertKind::Error),
            (&paused, WorkflowPushAlertKind::Paused),
        ] {
            assert_eq!(alert.alert_kind, expected_kind);
            assert_eq!(alert.run_id, "wfr-alert-7");
            assert_eq!(alert.feature_id, "feat-alert");
            assert_eq!(alert.project_name, "agent-desk");
            assert_eq!(alert.workflow_name, "Ship notifications");
        }
        assert_eq!(checkpoint.kind, "warn");
        assert_eq!(completed.kind, "done");
        assert_eq!(error.kind, "error");
        assert_eq!(paused.kind, "warn");
    }

    #[test]
    fn finish_new_session_dispatch_skips_session_linked_hook_when_run_cancelled_in_flight() {
        // Case 1: `cancel_run` called while `start_new_session` is in flight removes `in_flight_dispatch`.
        let env = TestEnv::new("cancel-in-flight-new-session");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);
        let hook = Arc::new(FakeTaskHook::new(false));
        hook.set_engine(engine.clone());
        engine.set_task_hook(hook.clone());

        let (rid_tx, rid_rx) = std::sync::mpsc::channel::<String>();
        let rid_rx = Mutex::new(rid_rx);
        let (sid_tx, sid_rx) = std::sync::mpsc::channel::<String>();
        runner.set_on_start_hook(Box::new(move |sid, eng| {
            let rid = rid_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .expect("run id sent");
            eng.cancel_run(&rid, CancelRunInput::default(), BASE_TS + 2_000)
                .expect("cancel while start_new_session is in flight");
            sid_tx.send(sid.to_string()).expect("send sid");
        }));

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Cancel In-Flight".into(),
                    workspace_path: "/ws/demo".into(),
                    feature_id: "feat-cancel-race".into(),
                    is_feature_planning: true,
                    steps: vec![WorkflowStepSpec {
                        id: "s0".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        session_mode: Some(WorkflowSessionMode::New),
                        task_id: "task-race".into(),
                        prompt: "Plan feature".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        rid_tx.send(run.id.clone()).unwrap();

        let _sid = sid_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("on_start_hook completed");
        engine.wait_dispatches_for_test();

        let current = engine.get_run(&run.id).unwrap();
        assert_eq!(current.status, WorkflowRunStatus::Cancelled);
        assert!(current.current_session_id.is_empty());
        assert_eq!(
            hook.calls(),
            vec![
                HookCall::StepStarted {
                    feature_id: "feat-cancel-race".into(),
                    task_id: "task-race".into(),
                    run_id: run.id.clone(),
                    now_ms: BASE_TS + 1_000,
                },
                HookCall::RunTerminal {
                    feature_id: "feat-cancel-race".into(),
                    run_id: run.id,
                    is_planning: true,
                    status: WorkflowRunStatus::Cancelled,
                    now_ms: BASE_TS + 2_000,
                },
            ]
        );
        engine.shutdown();

        // Case 2: Run persisted as `Cancelled` while `in_flight_dispatch` is still present
        // (hits the `run.status != Running` branch inside `finish_new_session_dispatch`).
        let env2 = TestEnv::new("cancel-persisted-new-session");
        let runner2 = Arc::new(FakeRunner::new());
        let notifier2 = Arc::new(FakeNotifier::new());
        let engine2 = make_engine(&env2, runner2.clone(), notifier2);
        let hook2 = Arc::new(FakeTaskHook::new(false));
        hook2.set_engine(engine2.clone());
        engine2.set_task_hook(hook2.clone());

        let store_for_hook = env2.store.clone();
        let (rid2_tx, rid2_rx) = std::sync::mpsc::channel::<String>();
        let rid2_rx = Mutex::new(rid2_rx);
        let (sid2_tx, sid2_rx) = std::sync::mpsc::channel::<String>();
        runner2.set_on_start_hook(Box::new(move |sid, eng| {
            let rid = rid2_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .expect("run id sent");
            let mut r = eng.get_run(&rid).expect("load run");
            r.status = WorkflowRunStatus::Cancelled;
            r.finished_at_ms = Some(BASE_TS + 2_000);
            upsert_workflow_run(&store_for_hook, &r).expect("persist cancelled");
            sid2_tx.send(sid.to_string()).expect("send sid");
        }));

        let run2 = engine2
            .start_run(
                StartRunInput {
                    name: "Cancel Persisted".into(),
                    workspace_path: "/ws/demo".into(),
                    feature_id: "feat-cancel-persisted".into(),
                    is_feature_planning: true,
                    steps: vec![WorkflowStepSpec {
                        id: "s0".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        session_mode: Some(WorkflowSessionMode::New),
                        task_id: "task-persisted".into(),
                        prompt: "Plan feature".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        rid2_tx.send(run2.id.clone()).unwrap();

        let sid2 = sid2_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("on_start_hook completed");
        engine2.wait_dispatches_for_test();

        let current2 = engine2.get_run(&run2.id).unwrap();
        assert_eq!(current2.status, WorkflowRunStatus::Cancelled);
        assert_eq!(current2.current_session_id, sid2);
        assert_eq!(
            hook2.calls(),
            vec![HookCall::StepStarted {
                feature_id: "feat-cancel-persisted".into(),
                task_id: "task-persisted".into(),
                run_id: run2.id,
                now_ms: BASE_TS + 1_000,
            }]
        );
        engine2.shutdown();
    }

    #[test]
    fn spec_draft_run_invokes_spec_draft_hook_callbacks_without_calling_task_plan_callbacks() {
        let env = TestEnv::new("spec-draft-hook");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);
        let hook = Arc::new(FakeTaskHook::new(false));
        hook.set_engine(engine.clone());
        engine.set_task_hook(hook.clone());

        runner.insert_session(WorkflowSessionRef {
            id: "sess-brainstorm".into(),
            workspace_path: "/ws/demo".into(),
            status: SessionStatus::Idle,
            ..Default::default()
        });

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Draft Spec".into(),
                    workspace_path: "/ws/demo".into(),
                    feature_id: "feat-spec".into(),
                    is_feature_spec_draft: true,
                    steps: vec![WorkflowStepSpec {
                        id: "s0".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        session_mode: Some(WorkflowSessionMode::Existing),
                        target_session_id: "sess-brainstorm".into(),
                        prompt: "Summarize spec".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        assert!(run.is_feature_spec_draft);
        engine.wait_dispatches_for_test();

        let spec_body = "# Feature Spec\n\nDetails here.";
        runner.set_session_idle("sess-brainstorm", spec_body);
        engine.handle_session_completed("sess-brainstorm", BASE_TS + 500);
        engine.wait_dispatches_for_test();

        assert_eq!(
            hook.calls(),
            vec![
                HookCall::SpecDraftCompleted {
                    feature_id: "feat-spec".into(),
                    run_id: run.id.clone(),
                    output_summary: spec_body.into(),
                    now_ms: BASE_TS + 500,
                },
                HookCall::SpecDraftTerminal {
                    feature_id: "feat-spec".into(),
                    run_id: run.id,
                    status: WorkflowRunStatus::Completed,
                    now_ms: BASE_TS + 500,
                },
            ]
        );
        engine.shutdown();
    }

    struct TempGitRepo {
        dir: PathBuf,
    }

    impl TempGitRepo {
        fn new(label: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-wf-dag-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let repo = Self { dir };
            repo.git(&["init", "-b", "main"]);
            repo.git(&["config", "user.email", "test@agent-desk.local"]);
            repo.git(&["config", "user.name", "Agent Desk Test"]);
            std::fs::write(repo.dir.join("README.md"), "init\n").unwrap();
            repo.git(&["add", "README.md"]);
            repo.git(&["commit", "-m", "initial commit"]);
            repo
        }

        fn path(&self) -> PathBuf {
            self.dir.clone()
        }

        fn git(&self, args: &[&str]) -> String {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&self.dir)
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
    }

    impl Drop for TempGitRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[derive(Clone)]
    struct DagMockRunner {
        repo_root: String,
        state: Arc<Mutex<DagMockState>>,
        pair: Arc<(Mutex<usize>, std::sync::Condvar)>,
        fail_a_tx: Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>>,
        fail_a_rx: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
        mode: DagMockMode,
    }

    #[derive(Clone, Copy)]
    enum DagMockMode {
        ParallelJoin,
        FailAHealthB,
        ConfirmGate,
    }

    #[derive(Default)]
    struct DagMockState {
        next_seq: u64,
        sessions: HashMap<String, WorkflowSessionRef>,
        outputs: HashMap<String, String>,
        active_ab: usize,
        max_active_ab: usize,
        start_order: Vec<String>,
        finish_order: Vec<String>,
        prompts_by_step: HashMap<String, String>,
        workspaces_by_step: HashMap<String, String>,
        c_saw_ab_done: bool,
    }

    impl DagMockRunner {
        fn new(repo_root: String, mode: DagMockMode) -> Self {
            let (tx, rx) = std::sync::mpsc::channel();
            Self {
                repo_root,
                state: Arc::new(Mutex::new(DagMockState {
                    next_seq: 1,
                    ..Default::default()
                })),
                pair: Arc::new((Mutex::new(0), std::sync::Condvar::new())),
                fail_a_tx: Arc::new(Mutex::new(Some(tx))),
                fail_a_rx: Arc::new(Mutex::new(Some(rx))),
                mode,
            }
        }
    }

    impl WorkflowSessionRunner for DagMockRunner {
        fn validate_workspace_path(
            &self,
            raw_path: &str,
        ) -> Result<(String, String), WorkflowError> {
            let trimmed = raw_path.trim().trim_end_matches('/');
            let name = trimmed.rsplit('/').next().unwrap_or(trimmed).to_string();
            Ok((trimmed.to_string(), name))
        }

        fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
            self.state
                .lock()
                .unwrap()
                .sessions
                .get(session_id.trim())
                .cloned()
        }

        fn is_session_busy(&self, session_id: &str) -> bool {
            self.state
                .lock()
                .unwrap()
                .sessions
                .get(session_id.trim())
                .is_some_and(|s| s.is_local_busy)
        }

        fn extract_session_output(&self, session_id: &str) -> String {
            self.state
                .lock()
                .unwrap()
                .outputs
                .get(session_id.trim())
                .cloned()
                .unwrap_or_default()
        }

        fn start_new_session(
            &self,
            params: WorkflowStartSessionParams,
        ) -> Result<String, WorkflowError> {
            let prompt = params.prompt.clone();
            let step_key = if prompt.contains("TASK_A") {
                "a"
            } else if prompt.contains("TASK_B") {
                "b"
            } else if prompt.contains("TASK_C") {
                "c"
            } else {
                "other"
            };

            match self.mode {
                DagMockMode::ParallelJoin => {
                    if step_key == "a" || step_key == "b" {
                        {
                            let mut st = self.state.lock().unwrap();
                            st.active_ab += 1;
                            if st.active_ab > st.max_active_ab {
                                st.max_active_ab = st.active_ab;
                            }
                            st.start_order.push(step_key.to_string());
                            st.prompts_by_step
                                .insert(step_key.to_string(), prompt.clone());
                            st.workspaces_by_step
                                .insert(step_key.to_string(), params.workspace_path.clone());
                        }
                        let (lock, cvar) = &*self.pair;
                        let mut count = lock.lock().unwrap();
                        *count += 1;
                        if *count >= 2 {
                            cvar.notify_all();
                        } else {
                            let (guard, timeout) = cvar
                                .wait_timeout_while(count, Duration::from_secs(2), |c| *c < 2)
                                .unwrap();
                            assert!(
                                !timeout.timed_out(),
                                "branches A and B did not run concurrently within 2s"
                            );
                            drop(guard);
                        }
                        let file_name = if step_key == "a" { "a.txt" } else { "b.txt" };
                        std::fs::write(
                            PathBuf::from(&params.workspace_path).join(file_name),
                            format!("from-{step_key}\n"),
                        )
                        .unwrap();
                        let mut st = self.state.lock().unwrap();
                        st.active_ab = st.active_ab.saturating_sub(1);
                        st.finish_order.push(step_key.to_string());
                    } else if step_key == "c" {
                        let mut st = self.state.lock().unwrap();
                        st.start_order.push("c".to_string());
                        st.prompts_by_step.insert("c".to_string(), prompt.clone());
                        st.workspaces_by_step
                            .insert("c".to_string(), params.workspace_path.clone());
                        st.c_saw_ab_done = st.finish_order.iter().any(|x| x == "a")
                            && st.finish_order.iter().any(|x| x == "b");
                        drop(st);
                        std::fs::write(
                            PathBuf::from(&params.workspace_path).join("c.txt"),
                            "from-c\n",
                        )
                        .unwrap();
                        self.state
                            .lock()
                            .unwrap()
                            .finish_order
                            .push("c".to_string());
                    }
                }
                DagMockMode::FailAHealthB => {
                    if step_key == "a" {
                        self.state.lock().unwrap().start_order.push("a".to_string());
                        if let Some(tx) = self.fail_a_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        return Err(WorkflowError::RunnerUnavailable("boom on A".to_string()));
                    }
                    if step_key == "b" {
                        self.state.lock().unwrap().start_order.push("b".to_string());
                        if let Some(rx) = self.fail_a_rx.lock().unwrap().take() {
                            let _ = rx.recv_timeout(Duration::from_secs(2));
                        }
                        std::fs::write(
                            PathBuf::from(&params.workspace_path).join("b.txt"),
                            "healthy-b\n",
                        )
                        .unwrap();
                        self.state
                            .lock()
                            .unwrap()
                            .finish_order
                            .push("b".to_string());
                    }
                    if step_key == "c" {
                        self.state.lock().unwrap().start_order.push("c".to_string());
                        return Err(WorkflowError::RunnerUnavailable(
                            "C must never run after A failed".to_string(),
                        ));
                    }
                }
                DagMockMode::ConfirmGate => {
                    let file_name = if step_key == "a" { "a.txt" } else { "b.txt" };
                    std::fs::write(
                        PathBuf::from(&params.workspace_path).join(file_name),
                        format!("from-{step_key}\n"),
                    )
                    .unwrap();
                    let mut st = self.state.lock().unwrap();
                    st.workspaces_by_step
                        .insert(step_key.to_string(), params.workspace_path.clone());
                    st.prompts_by_step
                        .insert(step_key.to_string(), prompt.clone());
                }
            }

            let workspace_path = params.workspace_path;
            assert!(
                workspace_path != self.repo_root || step_key == "other",
                "isolated DAG step ran directly inside primary repo root"
            );
            let mut st = self.state.lock().unwrap();
            let seq = st.next_seq;
            st.next_seq += 1;
            let sid = format!("dag-sess-{seq}");
            let output = format!("output-from-{}", step_key.to_ascii_uppercase());
            st.outputs.insert(sid.clone(), output.clone());
            st.sessions.insert(
                sid.clone(),
                WorkflowSessionRef {
                    id: sid.clone(),
                    workspace_path,
                    project_name: "dag-repo".into(),
                    title: params.session_title.unwrap_or_default(),
                    summary: output,
                    agent_type: params.agent_type,
                    status: SessionStatus::Idle,
                    is_local_busy: false,
                    ..Default::default()
                },
            );
            Ok(sid)
        }

        fn send_prompt(&self, _params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
            Err(WorkflowError::RunnerUnavailable(
                "worktree_isolated steps must force WorkflowSessionMode::New".to_string(),
            ))
        }

        fn stop_session(&self, _session_id: &str) -> bool {
            true
        }
    }

    fn make_dag_engine(
        env: &TestEnv,
        runner: Arc<dyn WorkflowSessionRunner>,
        notifier: Arc<FakeNotifier>,
    ) -> WorkflowEngine {
        WorkflowEngine::new(WorkflowEngineConfig {
            paths: env.paths.clone(),
            settings_store: Some(Arc::clone(&env.store)),
            runner: Some(runner),
            notifier: Some(notifier),
            node_id: String::new(),
        })
    }

    #[test]
    fn test_dag_run_executes_independent_branches_concurrently_before_join() {
        let env = TestEnv::new("dag-parallel-join");
        let repo = TempGitRepo::new("parallel-join");
        let repo_path = repo.path().to_string_lossy().to_string();
        let runner = Arc::new(DagMockRunner::new(
            repo_path.clone(),
            DagMockMode::ParallelJoin,
        ));
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_dag_engine(&env, runner.clone(), notifier);

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Parallel DAG".into(),
                    workspace_path: repo_path.clone(),
                    execution_policy: crate::workflow::ExecutionPolicy {
                        max_concurrency: 3,
                        evaluate_commands: vec![
                            "test -f a.txt && test -f b.txt && test -f c.txt".into(),
                        ],
                        enable_ai_review: false,
                        ..Default::default()
                    },
                    steps: vec![
                        WorkflowStepSpec {
                            id: "a".into(),
                            title: "Branch A".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "TASK_A".into(),
                            session_mode: Some(WorkflowSessionMode::Continue),
                            worktree_isolated: true,
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "b".into(),
                            title: "Branch B".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "TASK_B".into(),
                            session_mode: Some(WorkflowSessionMode::Continue),
                            worktree_isolated: true,
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "c".into(),
                            title: "Join C".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "TASK_C\n{{prev_output}}".into(),
                            session_mode: Some(WorkflowSessionMode::Continue),
                            depends_on: vec!["a".into(), "b".into()],
                            worktree_isolated: true,
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "eval".into(),
                            title: "Evaluate".into(),
                            kind: WorkflowStepKind::EvaluateResult,
                            depends_on: vec!["c".into()],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();

        engine.wait_dispatches_for_test();
        let final_run = engine.get_run(&run.id).unwrap();
        assert_eq!(final_run.status, WorkflowRunStatus::Completed);
        assert!(
            final_run
                .steps
                .iter()
                .all(|s| s.status == WorkflowStepStatus::Completed)
        );
        assert!(final_run.steps[0].merged_into_feature);
        assert!(final_run.steps[1].merged_into_feature);
        assert!(final_run.steps[2].merged_into_feature);
        assert!(!final_run.feature_branch.is_empty());
        assert_eq!(final_run.base_branch, "main");
        assert!(
            final_run.evaluation_report.contains("[PASS]"),
            "expected PASS in evaluation report, got: {}",
            final_run.evaluation_report
        );

        let st = runner.state.lock().unwrap();
        assert!(
            st.max_active_ab >= 2,
            "expected A and B to overlap concurrently"
        );
        assert!(
            st.c_saw_ab_done,
            "C must start only after A and B completed"
        );
        let c_prompt = st.prompts_by_step.get("c").unwrap();
        assert!(c_prompt.contains("output-from-A"), "c_prompt={c_prompt}");
        assert!(c_prompt.contains("output-from-B"), "c_prompt={c_prompt}");
        let ws_a = st.workspaces_by_step.get("a").unwrap();
        let ws_b = st.workspaces_by_step.get("b").unwrap();
        assert_ne!(ws_a, ws_b, "parallel branches must use separate worktrees");
        drop(st);

        // Primary repo root must remain clean on main without a.txt/b.txt/c.txt.
        let (branch, dirty) = crate::worktree::current_branch_and_dirty(&repo.path()).unwrap();
        assert_eq!(branch, "main");
        assert!(!dirty);
        assert!(!repo.path().join("a.txt").exists());
        assert!(!repo.path().join("b.txt").exists());
        assert!(!repo.path().join("c.txt").exists());
        engine.shutdown();
    }

    #[test]
    fn test_dag_run_continue_independent_finishes_healthy_branch_then_pauses() {
        let env = TestEnv::new("dag-continue-independent");
        let repo = TempGitRepo::new("continue-independent");
        let repo_path = repo.path().to_string_lossy().to_string();
        let runner = Arc::new(DagMockRunner::new(
            repo_path.clone(),
            DagMockMode::FailAHealthB,
        ));
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_dag_engine(&env, runner.clone(), notifier);

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Continue Independent DAG".into(),
                    workspace_path: repo_path,
                    execution_policy: crate::workflow::ExecutionPolicy {
                        autonomy_level: crate::workflow::AutonomyLevel::Bounded,
                        failure_policy: crate::workflow::FailurePolicy::ContinueIndependent,
                        max_concurrency: 2,
                        max_retries_per_step: 0,
                        enable_ai_review: false,
                        ..Default::default()
                    },
                    steps: vec![
                        WorkflowStepSpec {
                            id: "a".into(),
                            title: "Failing A".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "TASK_A".into(),
                            worktree_isolated: true,
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "b".into(),
                            title: "Healthy B".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "TASK_B".into(),
                            worktree_isolated: true,
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "c".into(),
                            title: "Blocked C".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "TASK_C".into(),
                            depends_on: vec!["a".into()],
                            worktree_isolated: true,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();

        engine.wait_dispatches_for_test();
        let final_run = engine.get_run(&run.id).unwrap();
        assert_eq!(final_run.status, WorkflowRunStatus::Paused);
        assert_eq!(final_run.steps[0].status, WorkflowStepStatus::Failed);
        assert_eq!(final_run.steps[1].status, WorkflowStepStatus::Completed);
        assert!(final_run.steps[1].merged_into_feature);
        assert_eq!(final_run.steps[2].status, WorkflowStepStatus::Skipped);
        assert!(
            final_run.supervisor_events.iter().any(|e| e.step_id == "a"
                && e.kind == crate::workflow::SupervisorEventKind::PauseForUser),
            "expected PauseForUser supervisor event for step a, got {:?}",
            final_run.supervisor_events
        );
        engine.shutdown();
    }

    #[test]
    fn test_dag_run_confirm_mode_merges_only_after_checkpoint_approval() {
        let env = TestEnv::new("dag-confirm-gate");
        let repo = TempGitRepo::new("confirm-gate");
        let repo_path = repo.path().to_string_lossy().to_string();
        let runner = Arc::new(DagMockRunner::new(
            repo_path.clone(),
            DagMockMode::ConfirmGate,
        ));
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_dag_engine(&env, runner, notifier);

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Confirm DAG".into(),
                    workspace_path: repo_path.clone(),
                    execution_policy: crate::workflow::ExecutionPolicy {
                        max_concurrency: 2,
                        enable_ai_review: false,
                        ..Default::default()
                    },
                    steps: vec![
                        WorkflowStepSpec {
                            id: "a".into(),
                            title: "Step A".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "TASK_A".into(),
                            worktree_isolated: true,
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "a_cp".into(),
                            title: "Approve A".into(),
                            kind: WorkflowStepKind::Checkpoint,
                            depends_on: vec!["a".into()],
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "b".into(),
                            title: "Step B".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "TASK_B".into(),
                            depends_on: vec!["a_cp".into()],
                            worktree_isolated: true,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();

        engine.wait_dispatches_for_test();
        let waiting = engine.get_run(&run.id).unwrap();
        assert_eq!(waiting.status, WorkflowRunStatus::WaitingCheckpoint);
        assert_eq!(waiting.steps[0].status, WorkflowStepStatus::Completed);
        assert!(!waiting.steps[0].merged_into_feature);
        assert_eq!(waiting.steps[1].status, WorkflowStepStatus::Waiting);
        assert_eq!(waiting.steps[2].status, WorkflowStepStatus::Pending);

        let integration_path = integration_worktree_path(&repo_path, &run.id).unwrap();
        assert!(
            !integration_path.join("a.txt").exists(),
            "a.txt must not be merged into integration worktree before checkpoint approval"
        );

        engine
            .decide_checkpoint(
                &run.id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Continue,
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        engine.wait_dispatches_for_test();

        let done = engine.get_run(&run.id).unwrap();
        assert_eq!(done.status, WorkflowRunStatus::Completed);
        assert!(done.steps[0].merged_into_feature);
        assert_eq!(done.steps[1].status, WorkflowStepStatus::Completed);
        assert_eq!(done.steps[2].status, WorkflowStepStatus::Completed);
        assert!(done.steps[2].merged_into_feature);
        assert!(integration_path.join("a.txt").exists());
        assert!(integration_path.join("b.txt").exists());
        engine.shutdown();
    }

    #[derive(Clone, Default)]
    struct EvalAiReviewRunner {
        state: Arc<Mutex<EvalAiReviewState>>,
    }

    #[derive(Default)]
    struct EvalAiReviewState {
        next_seq: u64,
        sessions: HashMap<String, WorkflowSessionRef>,
        outputs: HashMap<String, String>,
        order: Vec<String>,
    }

    impl WorkflowSessionRunner for EvalAiReviewRunner {
        fn validate_workspace_path(
            &self,
            raw_path: &str,
        ) -> Result<(String, String), WorkflowError> {
            let trimmed = raw_path.trim().trim_end_matches('/');
            let name = trimmed.rsplit('/').next().unwrap_or(trimmed).to_string();
            Ok((trimmed.to_string(), name))
        }

        fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
            self.state
                .lock()
                .unwrap()
                .sessions
                .get(session_id.trim())
                .cloned()
        }

        fn is_session_busy(&self, session_id: &str) -> bool {
            self.state
                .lock()
                .unwrap()
                .sessions
                .get(session_id.trim())
                .is_some_and(|s| s.is_local_busy)
        }

        fn extract_session_output(&self, session_id: &str) -> String {
            self.state
                .lock()
                .unwrap()
                .outputs
                .get(session_id.trim())
                .cloned()
                .unwrap_or_default()
        }

        fn start_new_session(
            &self,
            params: WorkflowStartSessionParams,
        ) -> Result<String, WorkflowError> {
            let label = if params.session_title.as_deref() == Some("Evaluate Result AI Review") {
                "ai_review"
            } else if params.prompt.contains("TASK_A") {
                std::fs::write(
                    PathBuf::from(&params.workspace_path).join("a.txt"),
                    "from-a\n",
                )
                .unwrap();
                "a"
            } else if params.prompt.contains("STEP_0") {
                "step_0"
            } else if params.prompt.contains("STEP_2") {
                "step_2"
            } else {
                "other"
            };
            let output = if label == "ai_review" {
                "LGTM from AI reviewer".to_string()
            } else {
                format!("done-{label}")
            };

            let mut st = self.state.lock().unwrap();
            st.next_seq += 1;
            let sid = format!("eval-sess-{}", st.next_seq);
            st.order.push(label.to_string());
            st.outputs.insert(sid.clone(), output.clone());
            st.sessions.insert(
                sid.clone(),
                WorkflowSessionRef {
                    id: sid.clone(),
                    workspace_path: params.workspace_path,
                    project_name: "eval-repo".into(),
                    title: params.session_title.unwrap_or_default(),
                    summary: output,
                    agent_type: params.agent_type,
                    status: SessionStatus::Idle,
                    is_local_busy: false,
                    ..Default::default()
                },
            );
            Ok(sid)
        }

        fn send_prompt(&self, _params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
            Ok(())
        }

        fn stop_session(&self, _session_id: &str) -> bool {
            true
        }
    }

    #[test]
    fn test_legacy_sequential_evaluate_result_with_ai_review_completes_sequentially() {
        let env = TestEnv::new("legacy-eval-ai-review");
        let repo = TempGitRepo::new("legacy-eval-ai-review");
        let repo_path = repo.path().to_string_lossy().to_string();
        let runner = Arc::new(EvalAiReviewRunner::default());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_dag_engine(&env, runner.clone(), notifier);

        let run = engine
            .start_run(
                StartRunInput {
                    name: "Legacy Eval AI Review".into(),
                    workspace_path: repo_path,
                    execution_policy: crate::workflow::ExecutionPolicy {
                        evaluate_commands: vec!["test -f README.md".into()],
                        enable_ai_review: true,
                        ..Default::default()
                    },
                    steps: vec![
                        WorkflowStepSpec {
                            id: "s0".into(),
                            title: "Step 0".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "STEP_0".into(),
                            session_mode: Some(WorkflowSessionMode::New),
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "s1".into(),
                            title: "Evaluate".into(),
                            kind: WorkflowStepKind::EvaluateResult,
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "s2".into(),
                            title: "Step 2".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "STEP_2".into(),
                            session_mode: Some(WorkflowSessionMode::New),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();

        engine.wait_dispatches_for_test();
        let done = engine.get_run(&run.id).unwrap();
        assert_eq!(done.status, WorkflowRunStatus::Completed);
        assert_eq!(done.current_step_index, 3);
        assert!(
            done.steps
                .iter()
                .all(|s| s.status == WorkflowStepStatus::Completed)
        );
        assert!(
            done.evaluation_report.contains("[PASS]"),
            "report={}",
            done.evaluation_report
        );
        assert!(
            done.evaluation_report.contains("## AI Review"),
            "report={}",
            done.evaluation_report
        );
        assert!(
            done.evaluation_report.contains("LGTM from AI reviewer"),
            "report={}",
            done.evaluation_report
        );
        assert_eq!(
            runner.state.lock().unwrap().order,
            vec!["step_0", "ai_review", "step_2"]
        );
        assert!(engine.lock_mu().dag_in_flight.is_empty());
        engine.shutdown();
    }

    #[test]
    fn test_dag_run_evaluate_result_with_ai_review_completes_without_hanging() {
        let env = TestEnv::new("dag-eval-ai-review");
        let repo = TempGitRepo::new("dag-eval-ai-review");
        let repo_path = repo.path().to_string_lossy().to_string();
        let runner = Arc::new(EvalAiReviewRunner::default());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_dag_engine(&env, runner.clone(), notifier);

        let run = engine
            .start_run(
                StartRunInput {
                    name: "DAG Eval AI Review".into(),
                    workspace_path: repo_path,
                    execution_policy: crate::workflow::ExecutionPolicy {
                        evaluate_commands: vec!["test -f a.txt".into()],
                        enable_ai_review: true,
                        ..Default::default()
                    },
                    steps: vec![
                        WorkflowStepSpec {
                            id: "a".into(),
                            title: "Task A".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "TASK_A".into(),
                            worktree_isolated: true,
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "eval".into(),
                            title: "Evaluate".into(),
                            kind: WorkflowStepKind::EvaluateResult,
                            depends_on: vec!["a".into()],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();

        engine.wait_dispatches_for_test();
        let done = engine.get_run(&run.id).unwrap();
        assert_eq!(done.status, WorkflowRunStatus::Completed);
        assert!(
            done.steps
                .iter()
                .all(|s| s.status == WorkflowStepStatus::Completed)
        );
        assert!(done.steps[0].merged_into_feature);
        assert!(
            done.evaluation_report.contains("[PASS]"),
            "report={}",
            done.evaluation_report
        );
        assert!(
            done.evaluation_report.contains("## AI Review"),
            "report={}",
            done.evaluation_report
        );
        assert!(
            done.evaluation_report.contains("LGTM from AI reviewer"),
            "report={}",
            done.evaluation_report
        );
        assert_eq!(runner.state.lock().unwrap().order, vec!["a", "ai_review"]);
        assert!(engine.lock_mu().dag_finalizing.is_empty());
        engine.shutdown();
    }

    #[test]
    fn test_start_run_early_error_does_not_leak_integration_worktree() {
        let env = TestEnv::new("dag-start-run-no-leak");
        let repo = TempGitRepo::new("dag-start-run-no-leak");
        let repo_path = repo.path().to_string_lossy().to_string();
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_engine(&env, runner.clone(), notifier);

        runner.insert_session(WorkflowSessionRef {
            id: "sess-busy-conflict".into(),
            workspace_path: repo_path.clone(),
            status: SessionStatus::Running,
            is_local_busy: true,
            ..Default::default()
        });

        let first = engine
            .start_run(
                StartRunInput {
                    name: "First Run".into(),
                    workspace_path: repo_path.clone(),
                    task_id: "task-conflict".into(),
                    attach_session_id: "sess-busy-conflict".into(),
                    steps: vec![WorkflowStepSpec {
                        id: "s0".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Wait".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        assert_eq!(first.status, WorkflowRunStatus::Running);

        let err = engine
            .start_run(
                StartRunInput {
                    name: "Conflicting DAG".into(),
                    workspace_path: repo_path,
                    task_id: "task-conflict".into(),
                    steps: vec![
                        WorkflowStepSpec {
                            id: "a".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "A".into(),
                            worktree_isolated: true,
                            ..Default::default()
                        },
                        WorkflowStepSpec {
                            id: "b".into(),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: "B".into(),
                            depends_on: vec!["a".into()],
                            worktree_isolated: true,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                BASE_TS + 100,
            )
            .unwrap_err();
        assert_eq!(err.code(), Some("task_in_workflow"));

        let wt_dir = repo.path().join(WORKTREE_DIR_NAME);
        let leaked_count = if wt_dir.exists() {
            std::fs::read_dir(&wt_dir)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(WORKTREE_PREFIX)
                })
                .count()
        } else {
            0
        };
        assert_eq!(
            leaked_count, 0,
            "failed start_run must not leave integration worktrees under .worktrees/"
        );
        engine.shutdown();
    }

    #[test]
    fn test_compile_feature_run_dag_executes_end_to_end_with_worktrees() {
        use crate::feature::{
            Feature, FeatureAdvanceMode, FeatureTask, FeatureTaskStatus, compile_feature_run,
        };

        #[derive(Default)]
        struct FeatureDagState {
            next_seq: u64,
            sessions: HashMap<String, WorkflowSessionRef>,
            outputs: HashMap<String, String>,
            workspaces: HashMap<String, String>,
            finished: Vec<String>,
        }

        #[derive(Clone, Default)]
        struct FeatureDagRunner {
            state: Arc<Mutex<FeatureDagState>>,
        }

        impl WorkflowSessionRunner for FeatureDagRunner {
            fn validate_workspace_path(
                &self,
                raw_path: &str,
            ) -> Result<(String, String), WorkflowError> {
                let trimmed = raw_path.trim().trim_end_matches('/');
                let name = trimmed.rsplit('/').next().unwrap_or(trimmed).to_string();
                Ok((trimmed.to_string(), name))
            }

            fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
                self.state
                    .lock()
                    .unwrap()
                    .sessions
                    .get(session_id.trim())
                    .cloned()
            }

            fn is_session_busy(&self, session_id: &str) -> bool {
                self.state
                    .lock()
                    .unwrap()
                    .sessions
                    .get(session_id.trim())
                    .is_some_and(|s| s.is_local_busy)
            }

            fn extract_session_output(&self, session_id: &str) -> String {
                self.state
                    .lock()
                    .unwrap()
                    .outputs
                    .get(session_id.trim())
                    .cloned()
                    .unwrap_or_default()
            }

            fn start_new_session(
                &self,
                params: WorkflowStartSessionParams,
            ) -> Result<String, WorkflowError> {
                let label = if params.session_title.as_deref() == Some("Evaluate Result AI Review")
                {
                    "ai_review"
                } else if params.prompt.contains("Current Task:\nTask T1") {
                    std::fs::write(PathBuf::from(&params.workspace_path).join("t1.txt"), "t1\n")
                        .unwrap();
                    "t1"
                } else if params.prompt.contains("Current Task:\nTask T2") {
                    std::fs::write(PathBuf::from(&params.workspace_path).join("t2.txt"), "t2\n")
                        .unwrap();
                    "t2"
                } else if params.prompt.contains("Current Task:\nTask T3") {
                    let st = self.state.lock().unwrap();
                    assert!(st.finished.iter().any(|x| x == "t1"));
                    assert!(st.finished.iter().any(|x| x == "t2"));
                    drop(st);
                    std::fs::write(PathBuf::from(&params.workspace_path).join("t3.txt"), "t3\n")
                        .unwrap();
                    "t3"
                } else {
                    panic!("unexpected prompt: {}", params.prompt);
                };

                let mut st = self.state.lock().unwrap();
                st.next_seq += 1;
                let sid = format!("feat-dag-sess-{}", st.next_seq);
                let output = if label == "ai_review" {
                    "AI review passed".to_string()
                } else {
                    format!("done-{label}")
                };
                st.workspaces
                    .insert(label.to_string(), params.workspace_path.clone());
                st.finished.push(label.to_string());
                st.outputs.insert(sid.clone(), output.clone());
                st.sessions.insert(
                    sid.clone(),
                    WorkflowSessionRef {
                        id: sid.clone(),
                        workspace_path: params.workspace_path,
                        project_name: "feat-dag-repo".into(),
                        title: params.session_title.unwrap_or_default(),
                        summary: output,
                        agent_type: params.agent_type,
                        status: SessionStatus::Idle,
                        is_local_busy: false,
                        ..Default::default()
                    },
                );
                Ok(sid)
            }

            fn send_prompt(&self, _params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
                Ok(())
            }

            fn stop_session(&self, _session_id: &str) -> bool {
                true
            }
        }

        let env = TestEnv::new("compile-feature-dag-e2e");
        let repo = TempGitRepo::new("compile-feature-dag-e2e");
        let repo_path = repo.path().to_string_lossy().to_string();
        let runner = Arc::new(FeatureDagRunner::default());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_dag_engine(&env, runner.clone(), notifier);
        engine.set_task_hook(Arc::new(FakeTaskHook::new(true)));

        let feature = Feature {
            id: "feat-dag".into(),
            project_name: "feat-dag-repo".into(),
            workspace_path: repo_path.clone(),
            title: "Compiled DAG Feature".into(),
            requirement: "Verify compiled DAG runs cleanly with worktrees".into(),
            confirmed: true,
            advance_mode: FeatureAdvanceMode::Auto,
            default_agent: AgentType::Codex,
            default_model: "gpt-5".into(),
            execution_policy: crate::workflow::ExecutionPolicy {
                max_concurrency: 2,
                evaluate_commands: vec![
                    "test -f t1.txt && test -f t2.txt && test -f t3.txt".into(),
                ],
                enable_ai_review: true,
                ..Default::default()
            },
            tasks: vec![
                FeatureTask {
                    id: "t1".into(),
                    title: "Task T1".into(),
                    status: FeatureTaskStatus::Todo,
                    order: 0,
                    ..Default::default()
                },
                FeatureTask {
                    id: "t2".into(),
                    title: "Task T2".into(),
                    status: FeatureTaskStatus::Todo,
                    order: 1,
                    ..Default::default()
                },
                FeatureTask {
                    id: "t3".into(),
                    title: "Task T3".into(),
                    status: FeatureTaskStatus::Todo,
                    order: 2,
                    depends_on: vec!["t1".into(), "t2".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let start_input = compile_feature_run(&feature, FeatureAdvanceMode::Auto, None).unwrap();
        for step in &start_input.steps {
            assert!(
                sanitize_segment(&step.id).is_ok(),
                "compiled step id '{}' failed sanitize_segment",
                step.id
            );
        }

        let run = engine.start_run(start_input, BASE_TS).unwrap();
        engine.wait_dispatches_for_test();
        let done = engine.get_run(&run.id).unwrap();
        assert_eq!(done.status, WorkflowRunStatus::Completed);
        assert!(
            done.steps
                .iter()
                .all(|s| s.status == WorkflowStepStatus::Completed)
        );
        assert!(
            done.steps
                .iter()
                .filter(|s| s.spec.worktree_isolated)
                .all(|s| s.merged_into_feature)
        );
        assert!(done.evaluation_report.contains("[PASS]"));
        assert!(done.evaluation_report.contains("## AI Review"));
        assert!(done.evaluation_report.contains("AI review passed"));

        let st = runner.state.lock().unwrap();
        let ws_t1 = st.workspaces.get("t1").unwrap();
        let ws_t2 = st.workspaces.get("t2").unwrap();
        assert_ne!(ws_t1, ws_t2);
        assert_ne!(ws_t1, &repo_path);
        assert_ne!(ws_t2, &repo_path);
        drop(st);

        let (branch, dirty) = current_branch_and_dirty(&repo.path()).unwrap();
        assert_eq!(branch, "main");
        assert!(!dirty);
        engine.shutdown();
    }

    #[test]
    fn test_handle_dag_merge_conflict_does_not_push_duplicate_resolver() {
        let env = TestEnv::new("dag-dup-conflict-resolver");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_dag_engine(&env, runner, notifier);

        let run = WorkflowRun {
            id: "run-dup-conflict".into(),
            name: "Dup Conflict".into(),
            workspace_path: "/tmp/ws".into(),
            status: WorkflowRunStatus::Running,
            execution_policy: crate::workflow::ExecutionPolicy {
                autonomy_level: crate::workflow::AutonomyLevel::High,
                ..Default::default()
            },
            steps: vec![
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "a".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        worktree_isolated: true,
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Completed,
                    worktree_branch: "ad/run-dup-conflict/a".into(),
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "b".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        worktree_isolated: true,
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Completed,
                    worktree_branch: "ad/run-dup-conflict/b".into(),
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "resolve-a".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        hidden_context: format!("{CONFLICT_RESOLVE_MARKER}a"),
                        injected_by_supervisor: true,
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Pending,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &run).unwrap();

        engine.handle_dag_merge_conflict(
            &run.id,
            1,
            crate::worktree::ConflictSummary {
                files: vec!["README.md".into()],
                has_binary: false,
                has_delete_modify: false,
            },
            BASE_TS + 10,
        );

        let updated = engine.get_run(&run.id).unwrap();
        let resolver_count = updated
            .steps
            .iter()
            .filter(|s| s.spec.hidden_context.starts_with(CONFLICT_RESOLVE_MARKER))
            .count();
        assert_eq!(resolver_count, 1);
        assert!(updated.supervisor_events.is_empty());
        assert_eq!(updated.steps[1].status, WorkflowStepStatus::Completed);
        assert!(!updated.steps[1].merged_into_feature);
        assert_eq!(updated.steps[1].worktree_branch, "ad/run-dup-conflict/b");
        engine.shutdown();
    }

    #[test]
    fn test_apply_dag_pause_for_conflict_resolve_marks_target_failed_and_skips_dependents() {
        let env = TestEnv::new("dag-conflict-resolve-fail");
        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_dag_engine(&env, runner, notifier);

        let mut run = WorkflowRun {
            id: "run-cf-fail".into(),
            name: "Conflict Fail".into(),
            workspace_path: "/tmp/ws".into(),
            status: WorkflowRunStatus::Running,
            execution_policy: crate::workflow::ExecutionPolicy {
                failure_policy: FailurePolicy::ContinueIndependent,
                ..Default::default()
            },
            steps: vec![
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "a".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        worktree_isolated: true,
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Completed,
                    worktree_path: "/tmp/wt-a".into(),
                    worktree_branch: "ad/run-cf-fail/a".into(),
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "b".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        depends_on: vec!["a".into()],
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Pending,
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "c".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        depends_on: vec!["b".into()],
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Pending,
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "resolve-a".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        hidden_context: format!("{CONFLICT_RESOLVE_MARKER}a"),
                        injected_by_supervisor: true,
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Running,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &run).unwrap();

        let action = engine.apply_dag_pause_for_user_locked(
            &env.store,
            &mut run,
            3,
            "resolver failed",
            "Conflict resolution failed",
            BASE_TS + 20,
        );

        assert_eq!(run.steps[0].status, WorkflowStepStatus::Failed);
        assert!(run.steps[0].worktree_branch.is_empty());
        assert!(run.steps[0].worktree_path.is_empty());
        assert_eq!(run.steps[1].status, WorkflowStepStatus::Skipped);
        assert_eq!(run.steps[2].status, WorkflowStepStatus::Skipped);
        assert_eq!(run.steps[3].status, WorkflowStepStatus::Failed);
        assert!(matches!(
            action,
            DagFailureAction::ContinueAfterPauseDecision {
                abort_integration_path: Some(_),
                ..
            }
        ));
        engine.shutdown();
    }

    #[test]
    fn test_confirm_mode_blocks_done_step_until_isolated_ancestor_merged() {
        let mut steps = vec![
            WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "task-t1-prompt".into(),
                    kind: WorkflowStepKind::AgentPrompt,
                    worktree_isolated: true,
                    ..Default::default()
                },
                status: WorkflowStepStatus::Completed,
                merged_into_feature: false,
                ..Default::default()
            },
            WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "task-t1-review".into(),
                    kind: WorkflowStepKind::UpdateTaskStatus,
                    depends_on: vec!["task-t1-prompt".into()],
                    ..Default::default()
                },
                status: WorkflowStepStatus::Pending,
                ..Default::default()
            },
            WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "task-t1-checkpoint".into(),
                    kind: WorkflowStepKind::Checkpoint,
                    depends_on: vec!["task-t1-review".into()],
                    ..Default::default()
                },
                status: WorkflowStepStatus::Pending,
                ..Default::default()
            },
            WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "task-t1-done".into(),
                    kind: WorkflowStepKind::UpdateTaskStatus,
                    depends_on: vec!["task-t1-checkpoint".into()],
                    ..Default::default()
                },
                status: WorkflowStepStatus::Pending,
                ..Default::default()
            },
        ];

        assert!(!has_unmerged_isolated_ancestor(&steps, 1));
        assert!(!has_unmerged_isolated_ancestor(&steps, 2));

        steps[1].status = WorkflowStepStatus::Completed;
        steps[2].status = WorkflowStepStatus::Completed;
        assert!(has_unmerged_isolated_ancestor(&steps, 3));

        steps[0].merged_into_feature = true;
        assert!(!has_unmerged_isolated_ancestor(&steps, 3));
    }

    #[test]
    fn test_injected_fix_step_auto_commits_integration_worktree_edits() {
        let env = TestEnv::new("dag-fix-autocommit");
        let repo = TempGitRepo::new("dag-fix-autocommit");
        let repo_path = repo.path().to_string_lossy().to_string();
        let run_id = "run-fix-autocommit";
        let branch = "feat/fix-autocommit";
        ensure_feature_branch(&repo.path(), branch).unwrap();
        let integration = prepare_integration_worktree(&repo.path(), run_id, branch).unwrap();

        let runner = Arc::new(FakeRunner::new());
        let notifier = Arc::new(FakeNotifier::new());
        let engine = make_dag_engine(&env, runner, notifier);

        let run = WorkflowRun {
            id: run_id.into(),
            name: "Fix Autocommit".into(),
            workspace_path: repo_path,
            feature_branch: branch.into(),
            status: WorkflowRunStatus::Running,
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "fix-1".into(),
                    kind: WorkflowStepKind::AgentPrompt,
                    worktree_isolated: false,
                    injected_by_supervisor: true,
                    ..Default::default()
                },
                status: WorkflowStepStatus::Running,
                ..Default::default()
            }],
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &run).unwrap();

        std::fs::write(integration.path.join("fix.txt"), "fixed\n").unwrap();
        engine.complete_dag_step_after_session(
            run_id,
            0,
            "sess-fix",
            "applied fix".into(),
            "applied fix".into(),
            BASE_TS + 30,
        );

        let (cur_branch, dirty) = current_branch_and_dirty(&integration.path).unwrap();
        assert_eq!(cur_branch, branch);
        assert!(!dirty, "fix step edits must be committed to feature_branch");
        let log_out = Command::new("git")
            .arg("-C")
            .arg(&integration.path)
            .args(["log", "-1", "--pretty=%s"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&log_out.stdout).trim(),
            "chore(workflow): fix step fix-1"
        );
        engine.shutdown();
    }
}
