use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};

use crate::hub_reader::path_basename;
use crate::models::{CoreError, SessionStatus, deserialize_null_default};

use super::WorkflowError;
use super::dag::{is_legacy_sequential, transitive_dependents};
use super::engine::{
    AdvanceEffects, BusyCheckOutcome, ERR_MSG_SESSION_ERROR, EngineState, PendingAdvance,
    RunnerSessionCache, TaskHookEvent, TaskStatusCache, WorkflowEngine, append_unique_string,
    collect_missing_with_ancestors, collect_run_session_ids, collect_spec_target_session_ids,
    current_epoch_ms, extract_output_from_cache, fail_step_and_run_locked, is_dag_run,
    run_terminal_hook_event, same_workspace_path, split_advance_outcome, valid_step_index,
    validate_existing_step_guards_from_cache,
};
use super::models::{
    WorkflowRetrySessionMode, WorkflowRun, WorkflowRunStatus, WorkflowSessionMode,
    WorkflowStepKind, WorkflowStepRun, WorkflowStepSpec, WorkflowStepStatus,
    deserialize_opt_retry_session_mode, next_step_id, step_specs_to_runs,
    validate_workflow_step_specs,
};
use super::store::{
    delete_workflow_run, get_workflow_run, list_workflow_runs, upsert_workflow_run,
    upsert_workflow_run_in_tx,
};

const ERR_MSG_SERVER_RESTART: &str = "Interrupted by server restart";
const PAUSE_REASON_SERVER_RESTART: &str =
    "Server restarted while workflow was running — review and click Resume";
const PAUSE_REASON_MANUAL_PAUSE: &str = "Paused manually";

/// Action selected when resuming a paused or failed workflow run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeRunAction {
    #[default]
    Retry,
    Skip,
}

impl<'de> Deserialize<'de> for ResumeRunAction {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let Some(raw) = Option::<String>::deserialize(deserializer)? else {
            return Ok(Self::Retry);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Self::Retry);
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "retry" => Ok(Self::Retry),
            "skip" => Ok(Self::Skip),
            other => Err(de::Error::unknown_variant(other, &["retry", "skip"])),
        }
    }
}

/// Request payload for `resume_run`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResumeRunInput {
    #[serde(default)]
    pub action: ResumeRunAction,
    #[serde(default, deserialize_with = "deserialize_opt_retry_session_mode")]
    pub retry_session_mode: Option<WorkflowRetrySessionMode>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub note: String,
}

/// Decision submitted when resolving a workflow run waiting at a checkpoint step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointDecisionAction {
    Continue,
    Retry,
    Cancel,
}

impl<'de> Deserialize<'de> for CheckpointDecisionAction {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "continue" => Ok(Self::Continue),
            "retry" => Ok(Self::Retry),
            "cancel" => Ok(Self::Cancel),
            other => Err(de::Error::unknown_variant(
                other,
                &["continue", "retry", "cancel"],
            )),
        }
    }
}

/// Request payload for `decide_checkpoint` (accepts `"action"` or `"decision"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointDecisionInput {
    #[serde(alias = "decision")]
    pub action: CheckpointDecisionAction,
    #[serde(default)]
    pub target_step_index: Option<usize>,
    #[serde(default, deserialize_with = "deserialize_opt_retry_session_mode")]
    pub retry_session_mode: Option<WorkflowRetrySessionMode>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub note: String,
}

impl Default for CheckpointDecisionInput {
    fn default() -> Self {
        Self {
            action: CheckpointDecisionAction::Continue,
            target_step_index: None,
            retry_session_mode: None,
            note: String::new(),
        }
    }
}

/// Request payload for `cancel_run`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CancelRunInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub stop_active_session: bool,
}

/// Request payload for `update_run_project`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateRunProjectInput {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub workspace_path: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub project_name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub node_id: String,
}

impl WorkflowEngine {
    /// Two-pass startup reconciliation checking `is_local_busy` only (ignoring stale snapshot
    /// statuses) and persisting paused states into `state.db` without writing to `hub.db`.
    pub fn reconcile_on_startup(&self) {
        let Some(ref store) = self.inner.settings_store else {
            return;
        };
        let now_ms = current_epoch_ms();

        let mut cache = self.new_session_cache();
        let initial_ids = {
            let _guard = self.lock_mu();
            let Ok(runs) = list_workflow_runs(&self.inner.paths, store) else {
                return;
            };
            let mut ids = Vec::new();
            for r in &runs {
                if r.status == WorkflowRunStatus::Running
                    || r.steps
                        .iter()
                        .any(|st| st.status == WorkflowStepStatus::Running)
                {
                    ids.extend(collect_run_session_ids(r));
                }
            }
            ids
        };
        if !initial_ids.is_empty() {
            self.populate_cache(&mut cache, &initial_ids, false);
        }

        let mut changed = false;
        for _ in 0..16 {
            enum ReconcileStep {
                Done(bool),
                NeedIds(Vec<String>),
            }

            let step = {
                let guard = self.lock_mu();
                let Ok(runs) = list_workflow_runs(&self.inner.paths, store) else {
                    return;
                };

                let mut missing = Vec::new();
                if cache.has_runner {
                    for r in &runs {
                        if r.status == WorkflowRunStatus::Running
                            || r.steps
                                .iter()
                                .any(|st| st.status == WorkflowStepStatus::Running)
                        {
                            for id in collect_run_session_ids(r) {
                                if !cache.contains(&id) {
                                    append_unique_string(&mut missing, &id);
                                }
                            }
                        }
                    }
                }
                if !missing.is_empty() {
                    ReconcileStep::NeedIds(missing)
                } else {
                    let mut pass_changed = false;

                    for waiters_only in [false, true] {
                        for mut run in runs.clone() {
                            if run.status != WorkflowRunStatus::Running {
                                if !waiters_only
                                    && matches!(
                                        run.status,
                                        WorkflowRunStatus::Paused
                                            | WorkflowRunStatus::Failed
                                            | WorkflowRunStatus::Cancelled
                                    )
                                {
                                    let mut step_changed = false;
                                    for st in &mut run.steps {
                                        if st.status != WorkflowStepStatus::Running {
                                            continue;
                                        }
                                        let st_sid = st.session_id.trim();
                                        let st_live = !st_sid.is_empty()
                                            && cache.is_session_local_busy(st_sid);
                                        if !st_live {
                                            st.status = WorkflowStepStatus::Failed;
                                            st.error_message = ERR_MSG_SERVER_RESTART.to_string();
                                            st.finished_at_ms = Some(now_ms);
                                            step_changed = true;
                                        }
                                    }
                                    if step_changed {
                                        run.updated_at_ms = now_ms;
                                        if upsert_workflow_run(store, &run).is_ok() {
                                            pass_changed = true;
                                        }
                                    }
                                }
                                continue;
                            }
                            let wait_target = run.waiting_target_session_id.trim().to_string();
                            let is_waiter = !wait_target.is_empty();
                            if is_waiter != waiters_only {
                                continue;
                            }

                            let is_dag = is_dag_run(&run);
                            let session_live = if is_waiter {
                                cache.session_exists(&wait_target)
                                    && matches!(
                                        self.is_session_busy_for_target_locked(
                                            &guard,
                                            store,
                                            &cache,
                                            &wait_target,
                                            &run.id,
                                        ),
                                        BusyCheckOutcome::Busy
                                    )
                            } else if is_dag {
                                let waiting_live = run.waiting_current_turn && {
                                    let sid = run.current_session_id.trim();
                                    !sid.is_empty() && cache.is_session_local_busy(sid)
                                };
                                let any_step_live = run.steps.iter().any(|st| {
                                    if st.status != WorkflowStepStatus::Running {
                                        return false;
                                    }
                                    let st_sid = st.session_id.trim();
                                    !st_sid.is_empty() && cache.is_session_local_busy(st_sid)
                                });
                                waiting_live || any_step_live
                            } else {
                                let sid = run.current_session_id.trim();
                                let is_local_busy =
                                    !sid.is_empty() && cache.is_session_local_busy(sid);
                                if !is_local_busy {
                                    false
                                } else if run.waiting_current_turn {
                                    true
                                } else {
                                    valid_step_index(&run).is_some_and(|idx| {
                                        let active = &run.steps[idx];
                                        active.status == WorkflowStepStatus::Running
                                            && active.session_id.trim() == sid
                                    })
                                }
                            };

                            if is_dag && !run.waiting_current_turn && !is_waiter {
                                let mut dead_step_changed = false;
                                for st in &mut run.steps {
                                    if st.status != WorkflowStepStatus::Running {
                                        continue;
                                    }
                                    let st_sid = st.session_id.trim();
                                    let st_live =
                                        !st_sid.is_empty() && cache.is_session_local_busy(st_sid);
                                    if !st_live {
                                        st.status = WorkflowStepStatus::Failed;
                                        st.error_message = ERR_MSG_SERVER_RESTART.to_string();
                                        st.finished_at_ms = Some(now_ms);
                                        dead_step_changed = true;
                                    }
                                }
                                if session_live {
                                    if dead_step_changed {
                                        run.updated_at_ms = now_ms;
                                        if upsert_workflow_run(store, &run).is_ok() {
                                            pass_changed = true;
                                        }
                                    }
                                    continue;
                                }
                            } else if session_live {
                                continue;
                            }

                            if !is_dag
                                && !run.waiting_current_turn
                                && !is_waiter
                                && let Some(idx) = valid_step_index(&run)
                                && run.steps[idx].status == WorkflowStepStatus::Running
                            {
                                run.steps[idx].status = WorkflowStepStatus::Failed;
                                run.steps[idx].error_message = ERR_MSG_SERVER_RESTART.to_string();
                                run.steps[idx].finished_at_ms = Some(now_ms);
                            }
                            run.status = WorkflowRunStatus::Paused;
                            run.pause_reason = PAUSE_REASON_SERVER_RESTART.to_string();
                            run.updated_at_ms = now_ms;
                            if upsert_workflow_run(store, &run).is_ok() {
                                pass_changed = true;
                            }
                        }
                    }

                    self.rebuild_auto_approve_sessions_locked(store);
                    ReconcileStep::Done(pass_changed)
                }
            };

            match step {
                ReconcileStep::Done(pass_changed) => {
                    changed = pass_changed;
                    break;
                }
                ReconcileStep::NeedIds(missing) => {
                    self.populate_cache(&mut cache, &missing, false);
                }
            }
        }

        if changed {
            self.notify_state_changed();
        }
    }

    /// Transitions a `Running` workflow run to `Paused` without interrupting any running turn.
    pub fn pause_run(&self, id: &str, now_ms: i64) -> Result<WorkflowRun, WorkflowError> {
        let store = self.require_store()?;
        let rid = id.trim();
        if rid.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_run_id",
                message: "Workflow run id is required".to_string(),
            });
        }

        let run = {
            let _guard = self.lock_mu();
            let mut run = get_workflow_run(&self.inner.paths, store, rid)?.ok_or_else(|| {
                WorkflowError::NotFound {
                    code: "workflow_run_not_found",
                    message: format!("Workflow run '{rid}' not found"),
                }
            })?;
            if run.status != WorkflowRunStatus::Running {
                return Err(WorkflowError::InvalidTransition {
                    code: "invalid_transition",
                    message: format!(
                        "Cannot pause workflow run in status '{}'",
                        run.status.as_str()
                    ),
                });
            }
            run.status = WorkflowRunStatus::Paused;
            run.pause_reason = PAUSE_REASON_MANUAL_PAUSE.to_string();
            run.updated_at_ms = now_ms;
            upsert_workflow_run(store, &run)?;
            self.rebuild_auto_approve_sessions_locked(store);
            run
        };

        self.notify_state_changed();
        Ok(run)
    }

    /// Resumes, retries, or skips the current step of a `Paused` or `Failed` workflow run.
    pub fn resume_run(
        &self,
        id: &str,
        input: ResumeRunInput,
        now_ms: i64,
    ) -> Result<WorkflowRun, WorkflowError> {
        let store = self.require_store()?;
        let rid = id.trim();
        if rid.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_run_id",
                message: "Workflow run id is required".to_string(),
            });
        }
        if input.note.contains('\0') {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_note",
                message: "Note cannot contain NUL bytes".to_string(),
            });
        }
        let action = input.action;
        let retry_mode = input
            .retry_session_mode
            .unwrap_or(WorkflowRetrySessionMode::Reuse);
        let note = input.note.trim().to_string();

        let mut cache = self.new_session_cache();
        let mut task_cache = TaskStatusCache::default();

        enum ResumeStep {
            NeedFetch {
                ids: Vec<String>,
                need_output: bool,
                need_raw_output: bool,
            },
            Done {
                run: Box<WorkflowRun>,
                eff: Option<AdvanceEffects>,
                pending_advance: Option<PendingAdvance>,
                pushes: Vec<super::engine::WorkflowPushAlert>,
                hook_events: Vec<TaskHookEvent>,
            },
        }

        let mut step_result = None;
        for _ in 0..16 {
            let step = {
                let mut guard = self.lock_mu();
                if guard.closed {
                    return Err(WorkflowError::RunnerUnavailable(
                        "Workflow engine is shutting down".to_string(),
                    ));
                }
                let mut run =
                    get_workflow_run(&self.inner.paths, store, rid)?.ok_or_else(|| {
                        WorkflowError::NotFound {
                            code: "workflow_run_not_found",
                            message: format!("Workflow run '{rid}' not found"),
                        }
                    })?;
                if !matches!(
                    run.status,
                    WorkflowRunStatus::Paused | WorkflowRunStatus::Failed
                ) {
                    return Err(WorkflowError::InvalidTransition {
                        code: "invalid_transition",
                        message: format!(
                            "Cannot resume workflow run in status '{}'",
                            run.status.as_str()
                        ),
                    });
                }

                // Collect any uncached session info / output BEFORE mutating `run` or holding `mu`
                // across any `WorkflowSessionRunner` call.
                let needed_fetch = if !cache.has_runner {
                    None
                } else if run.waiting_current_turn
                    && !cache.has_entry(&run.current_session_id, true)
                {
                    Some((vec![run.current_session_id.clone()], true, false))
                } else if !run.waiting_target_session_id.trim().is_empty()
                    && action != ResumeRunAction::Skip
                    && !cache.has_entry(&run.waiting_target_session_id, false)
                {
                    Some((vec![run.waiting_target_session_id.clone()], false, false))
                } else if action != ResumeRunAction::Skip
                    && !guard.in_flight_dispatch.contains_key(&run.id)
                    && let Some(idx) = valid_step_index(&run)
                    && run.steps[idx].status == WorkflowStepStatus::Running
                    && !run.steps[idx].session_id.trim().is_empty()
                    && !cache.has_entry_with_raw(
                        &run.steps[idx].session_id,
                        true,
                        run.is_feature_planning,
                    )
                {
                    Some((
                        vec![run.steps[idx].session_id.clone()],
                        true,
                        run.is_feature_planning,
                    ))
                } else {
                    let missing = collect_missing_with_ancestors(
                        &cache,
                        &collect_run_session_ids(&run),
                        false,
                    );
                    (!missing.is_empty()).then_some((missing, false, false))
                };

                if let Some((ids, need_output, need_raw_output)) = needed_fetch {
                    ResumeStep::NeedFetch {
                        ids,
                        need_output,
                        need_raw_output,
                    }
                } else if run.waiting_current_turn {
                    let sess_opt = cache.get_session(&run.current_session_id);
                    if cache.is_session_busy(&run.current_session_id) {
                        run.status = WorkflowRunStatus::Running;
                        run.pause_reason.clear();
                        run.error_message.clear();
                        run.updated_at_ms = now_ms;
                        upsert_workflow_run(store, &run)?;
                        self.rebuild_auto_approve_sessions_locked(store);
                        ResumeStep::Done {
                            run: Box::new(run),
                            eff: None,
                            pending_advance: None,
                            pushes: Vec::new(),
                            hook_events: Vec::new(),
                        }
                    } else {
                        let fallback = sess_opt.as_ref().map(|s| s.summary.as_str()).unwrap_or("");
                        run.initial_output =
                            extract_output_from_cache(&cache, &run.current_session_id, fallback);
                        run.waiting_current_turn = false;
                        run.current_step_index = 0;
                        run.status = WorkflowRunStatus::Running;
                        run.pause_reason.clear();
                        run.error_message.clear();
                        run.updated_at_ms = now_ms;
                        upsert_workflow_run(store, &run)?;
                        let outcome = self.advance_run_locked_with_cache(
                            &mut guard,
                            store,
                            &cache,
                            &mut task_cache,
                            &mut run,
                            now_ms,
                        )?;
                        let (eff, pending_advance) = split_advance_outcome(&run.id, outcome);
                        self.rebuild_auto_approve_sessions_locked(store);
                        ResumeStep::Done {
                            run: Box::new(run),
                            eff,
                            pending_advance,
                            pushes: Vec::new(),
                            hook_events: Vec::new(),
                        }
                    }
                } else if !run.waiting_target_session_id.trim().is_empty() {
                    let wait_target = run.waiting_target_session_id.trim().to_string();
                    if action == ResumeRunAction::Skip
                        && let Some(idx) = valid_step_index(&run)
                    {
                        run.waiting_target_session_id.clear();
                        let step = &mut run.steps[idx];
                        step.status = WorkflowStepStatus::Skipped;
                        step.finished_at_ms = Some(now_ms);
                        step.note = note.clone();
                        step.pending_retry_note.clear();
                        step.pending_retry_mode = None;
                        run.current_step_index = run.current_step_index.saturating_add(1);
                        run.status = WorkflowRunStatus::Running;
                        run.pause_reason.clear();
                        run.error_message.clear();
                        run.updated_at_ms = now_ms;
                        upsert_workflow_run(store, &run)?;
                        let outcome = self.advance_run_locked_with_cache(
                            &mut guard,
                            store,
                            &cache,
                            &mut task_cache,
                            &mut run,
                            now_ms,
                        )?;
                        let (eff, pending_advance) = split_advance_outcome(&run.id, outcome);
                        self.rebuild_auto_approve_sessions_locked(store);
                        ResumeStep::Done {
                            run: Box::new(run),
                            eff,
                            pending_advance,
                            pushes: Vec::new(),
                            hook_events: Vec::new(),
                        }
                    } else {
                        let target_exists = cache.session_exists(&wait_target);
                        let is_busy = if target_exists {
                            matches!(
                                self.is_session_busy_for_target_locked(
                                    &guard,
                                    store,
                                    &cache,
                                    &wait_target,
                                    &run.id,
                                ),
                                BusyCheckOutcome::Busy
                            )
                        } else {
                            false
                        };
                        if target_exists && is_busy {
                            run.status = WorkflowRunStatus::Running;
                            run.pause_reason.clear();
                            run.error_message.clear();
                            run.updated_at_ms = now_ms;
                            upsert_workflow_run(store, &run)?;
                            self.rebuild_auto_approve_sessions_locked(store);
                            ResumeStep::Done {
                                run: Box::new(run),
                                eff: None,
                                pending_advance: None,
                                pushes: Vec::new(),
                                hook_events: Vec::new(),
                            }
                        } else {
                            run.waiting_target_session_id.clear();
                            if let Some(idx) = valid_step_index(&run)
                                && run.steps[idx].status == WorkflowStepStatus::Waiting
                            {
                                run.steps[idx].status = WorkflowStepStatus::Pending;
                                run.steps[idx].note.clear();
                            }
                            run.status = WorkflowRunStatus::Running;
                            run.pause_reason.clear();
                            run.error_message.clear();
                            run.updated_at_ms = now_ms;
                            upsert_workflow_run(store, &run)?;
                            let outcome = self.advance_run_locked_with_cache(
                                &mut guard,
                                store,
                                &cache,
                                &mut task_cache,
                                &mut run,
                                now_ms,
                            )?;
                            let (eff, pending_advance) = split_advance_outcome(&run.id, outcome);
                            self.rebuild_auto_approve_sessions_locked(store);
                            ResumeStep::Done {
                                run: Box::new(run),
                                eff,
                                pending_advance,
                                pushes: Vec::new(),
                                hook_events: Vec::new(),
                            }
                        }
                    }
                } else if run.current_step_index >= run.steps.len() as isize {
                    run.status = WorkflowRunStatus::Running;
                    run.pause_reason.clear();
                    run.error_message.clear();
                    run.updated_at_ms = now_ms;
                    upsert_workflow_run(store, &run)?;
                    let outcome = self.advance_run_locked_with_cache(
                        &mut guard,
                        store,
                        &cache,
                        &mut task_cache,
                        &mut run,
                        now_ms,
                    )?;
                    let (eff, pending_advance) = split_advance_outcome(&run.id, outcome);
                    self.rebuild_auto_approve_sessions_locked(store);
                    ResumeStep::Done {
                        run: Box::new(run),
                        eff,
                        pending_advance,
                        pushes: Vec::new(),
                        hook_events: Vec::new(),
                    }
                } else if run.current_step_index < 0 {
                    return Err(WorkflowError::InvalidTransition {
                        code: "invalid_transition",
                        message: format!("Invalid currentStepIndex {}", run.current_step_index),
                    });
                } else {
                    let idx = run.current_step_index as usize;
                    let step_status = run.steps[idx].status;

                    if action == ResumeRunAction::Skip {
                        if !matches!(
                            step_status,
                            WorkflowStepStatus::Failed | WorkflowStepStatus::Pending
                        ) {
                            return Err(WorkflowError::InvalidTransition {
                                code: "invalid_transition",
                                message: format!(
                                    "Cannot skip step in status '{}'",
                                    step_status.as_str()
                                ),
                            });
                        }
                        {
                            let step = &mut run.steps[idx];
                            step.status = WorkflowStepStatus::Skipped;
                            if !note.is_empty() {
                                step.note = note.clone();
                            }
                            step.error_message.clear();
                            step.pending_retry_note.clear();
                            step.pending_retry_mode = None;
                            step.finished_at_ms = Some(now_ms);
                        }
                        run.current_step_index = run.current_step_index.saturating_add(1);
                        run.status = WorkflowRunStatus::Running;
                        run.pause_reason.clear();
                        run.error_message.clear();
                        run.updated_at_ms = now_ms;
                        upsert_workflow_run(store, &run)?;
                        let outcome = self.advance_run_locked_with_cache(
                            &mut guard,
                            store,
                            &cache,
                            &mut task_cache,
                            &mut run,
                            now_ms,
                        )?;
                        let (eff, pending_advance) = split_advance_outcome(&run.id, outcome);
                        self.rebuild_auto_approve_sessions_locked(store);
                        ResumeStep::Done {
                            run: Box::new(run),
                            eff,
                            pending_advance,
                            pushes: Vec::new(),
                            hook_events: Vec::new(),
                        }
                    } else {
                        match step_status {
                            WorkflowStepStatus::Failed | WorkflowStepStatus::Pending => {
                                {
                                    let step = &mut run.steps[idx];
                                    if step.spec.kind == WorkflowStepKind::AgentPrompt {
                                        if !note.is_empty() {
                                            step.pending_retry_note = note.clone();
                                        }
                                        let effective_mode = if step.pending_retry_mode
                                            == Some(WorkflowRetrySessionMode::New)
                                        {
                                            WorkflowRetrySessionMode::New
                                        } else {
                                            retry_mode
                                        };
                                        step.pending_retry_mode = Some(effective_mode);
                                    }
                                    step.status = WorkflowStepStatus::Pending;
                                    step.error_message.clear();
                                    step.finished_at_ms = None;
                                }
                                run.status = WorkflowRunStatus::Running;
                                run.pause_reason.clear();
                                run.error_message.clear();
                                run.updated_at_ms = now_ms;
                                upsert_workflow_run(store, &run)?;
                                let outcome = self.advance_run_locked_with_cache(
                                    &mut guard,
                                    store,
                                    &cache,
                                    &mut task_cache,
                                    &mut run,
                                    now_ms,
                                )?;
                                let (eff, pending_advance) =
                                    split_advance_outcome(&run.id, outcome);
                                self.rebuild_auto_approve_sessions_locked(store);
                                ResumeStep::Done {
                                    run: Box::new(run),
                                    eff,
                                    pending_advance,
                                    pushes: Vec::new(),
                                    hook_events: Vec::new(),
                                }
                            }
                            WorkflowStepStatus::Running => {
                                if guard.in_flight_dispatch.contains_key(&run.id) {
                                    run.status = WorkflowRunStatus::Running;
                                    run.pause_reason.clear();
                                    run.error_message.clear();
                                    run.updated_at_ms = now_ms;
                                    upsert_workflow_run(store, &run)?;
                                    self.rebuild_auto_approve_sessions_locked(store);
                                    ResumeStep::Done {
                                        run: Box::new(run),
                                        eff: None,
                                        pending_advance: None,
                                        pushes: Vec::new(),
                                        hook_events: Vec::new(),
                                    }
                                } else {
                                    let sid = run.steps[idx].session_id.trim().to_string();
                                    let sess_opt = cache.get_session(&sid);

                                    if cache.is_session_busy(&sid) {
                                        run.status = WorkflowRunStatus::Running;
                                        run.pause_reason.clear();
                                        run.error_message.clear();
                                        run.updated_at_ms = now_ms;
                                        upsert_workflow_run(store, &run)?;
                                        self.rebuild_auto_approve_sessions_locked(store);
                                        ResumeStep::Done {
                                            run: Box::new(run),
                                            eff: None,
                                            pending_advance: None,
                                            pushes: Vec::new(),
                                            hook_events: Vec::new(),
                                        }
                                    } else if let Some(ref sess) = sess_opt
                                        && sess.status == SessionStatus::Idle
                                    {
                                        let (output, hook_output) =
                                            super::engine::extract_step_outputs_from_cache(
                                                &cache,
                                                &run,
                                                &sid,
                                                &sess.summary,
                                            );
                                        run.status = WorkflowRunStatus::Running;
                                        run.pause_reason.clear();
                                        run.error_message.clear();
                                        let completed_ev =
                                            super::engine::complete_step_with_hook_output_locked(
                                                &mut run,
                                                idx,
                                                output,
                                                hook_output,
                                                now_ms,
                                            );
                                        upsert_workflow_run(store, &run)?;
                                        let outcome = self.advance_run_locked_with_cache(
                                            &mut guard,
                                            store,
                                            &cache,
                                            &mut task_cache,
                                            &mut run,
                                            now_ms,
                                        )?;
                                        let (eff, pending_advance) =
                                            split_advance_outcome(&run.id, outcome);
                                        let mut combined = AdvanceEffects {
                                            hook_events: vec![completed_ev],
                                            ..AdvanceEffects::default()
                                        };
                                        if let Some(e) = eff {
                                            super::engine::append_effects(&mut combined, e);
                                        }
                                        self.rebuild_auto_approve_sessions_locked(store);
                                        ResumeStep::Done {
                                            run: Box::new(run),
                                            eff: Some(combined),
                                            pending_advance,
                                            pushes: Vec::new(),
                                            hook_events: Vec::new(),
                                        }
                                    } else if let Some(ref sess) = sess_opt
                                        && sess.status == SessionStatus::Error
                                    {
                                        let msg = if sess.summary.trim().is_empty() {
                                            ERR_MSG_SESSION_ERROR
                                        } else {
                                            sess.summary.trim()
                                        };
                                        let (alert, events) =
                                            fail_step_and_run_locked(&mut run, idx, msg, now_ms);
                                        upsert_workflow_run(store, &run)?;
                                        self.rebuild_auto_approve_sessions_locked(store);
                                        ResumeStep::Done {
                                            run: Box::new(run),
                                            eff: None,
                                            pending_advance: None,
                                            pushes: vec![alert],
                                            hook_events: events.to_vec(),
                                        }
                                    } else {
                                        {
                                            let step = &mut run.steps[idx];
                                            if step.spec.kind == WorkflowStepKind::AgentPrompt {
                                                if !note.is_empty() {
                                                    step.pending_retry_note = note.clone();
                                                }
                                                step.pending_retry_mode = Some(retry_mode);
                                            }
                                            step.session_id.clear();
                                            step.status = WorkflowStepStatus::Pending;
                                            step.error_message.clear();
                                            step.finished_at_ms = None;
                                        }
                                        run.status = WorkflowRunStatus::Running;
                                        run.pause_reason.clear();
                                        run.error_message.clear();
                                        run.updated_at_ms = now_ms;
                                        upsert_workflow_run(store, &run)?;
                                        let outcome = self.advance_run_locked_with_cache(
                                            &mut guard,
                                            store,
                                            &cache,
                                            &mut task_cache,
                                            &mut run,
                                            now_ms,
                                        )?;
                                        let (eff, pending_advance) =
                                            split_advance_outcome(&run.id, outcome);
                                        self.rebuild_auto_approve_sessions_locked(store);
                                        ResumeStep::Done {
                                            run: Box::new(run),
                                            eff,
                                            pending_advance,
                                            pushes: Vec::new(),
                                            hook_events: Vec::new(),
                                        }
                                    }
                                }
                            }
                            WorkflowStepStatus::Completed | WorkflowStepStatus::Skipped => {
                                let specs: Vec<WorkflowStepSpec> =
                                    run.steps.iter().map(|s| s.spec.clone()).collect();
                                if !is_legacy_sequential(&specs) {
                                    let mut reset_any_failed = false;
                                    for step in &mut run.steps {
                                        if step.status == WorkflowStepStatus::Failed {
                                            if step.spec.kind == WorkflowStepKind::AgentPrompt {
                                                if !note.is_empty() {
                                                    step.pending_retry_note = note.clone();
                                                }
                                                let effective_mode = if step.pending_retry_mode
                                                    == Some(WorkflowRetrySessionMode::New)
                                                {
                                                    WorkflowRetrySessionMode::New
                                                } else {
                                                    retry_mode
                                                };
                                                step.pending_retry_mode = Some(effective_mode);
                                            }
                                            step.status = WorkflowStepStatus::Pending;
                                            step.error_message.clear();
                                            step.finished_at_ms = None;
                                            reset_any_failed = true;
                                        }
                                    }
                                    if reset_any_failed {
                                        for step in &mut run.steps {
                                            if step.status == WorkflowStepStatus::Skipped
                                                && step
                                                    .note
                                                    .starts_with("Skipped (fail_fast) after step ")
                                            {
                                                step.status = WorkflowStepStatus::Pending;
                                                step.note.clear();
                                                step.finished_at_ms = None;
                                            }
                                        }
                                    }
                                }
                                run.status = WorkflowRunStatus::Running;
                                run.pause_reason.clear();
                                run.error_message.clear();
                                run.updated_at_ms = now_ms;
                                upsert_workflow_run(store, &run)?;
                                let outcome = self.advance_run_locked_with_cache(
                                    &mut guard,
                                    store,
                                    &cache,
                                    &mut task_cache,
                                    &mut run,
                                    now_ms,
                                )?;
                                let (eff, pending_advance) =
                                    split_advance_outcome(&run.id, outcome);
                                self.rebuild_auto_approve_sessions_locked(store);
                                ResumeStep::Done {
                                    run: Box::new(run),
                                    eff,
                                    pending_advance,
                                    pushes: Vec::new(),
                                    hook_events: Vec::new(),
                                }
                            }
                            WorkflowStepStatus::Waiting => {
                                return Err(WorkflowError::InvalidTransition {
                                    code: "invalid_transition",
                                    message: "Cannot resume step in 'waiting' status".to_string(),
                                });
                            }
                        }
                    }
                }
            };

            match step {
                ResumeStep::NeedFetch {
                    ids,
                    need_output,
                    need_raw_output,
                } => {
                    self.populate_cache_with_raw(&mut cache, &ids, need_output, need_raw_output);
                }
                ResumeStep::Done {
                    run,
                    eff,
                    pending_advance,
                    pushes,
                    hook_events,
                } => {
                    step_result = Some((*run, eff, pending_advance, pushes, hook_events));
                    break;
                }
            }
        }

        let (mut run_out, mut eff_opt, pending_advance, pushes, hook_events) = step_result
            .ok_or_else(|| {
                WorkflowError::RunnerUnavailable(
                    "Workflow session resolution retry limit reached".into(),
                )
            })?;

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
        self.emit_hook_events(hook_events);
        for alert in pushes {
            self.send_push(alert);
        }
        if let Some(eff) = eff_opt {
            self.execute_effects(eff);
        }
        Ok(run_out)
    }

    /// Resolves a run standing at a `Checkpoint` step (`continue`, `retry`, or `cancel`).
    pub fn decide_checkpoint(
        &self,
        id: &str,
        input: CheckpointDecisionInput,
        now_ms: i64,
    ) -> Result<WorkflowRun, WorkflowError> {
        let store = self.require_store()?;
        let rid = id.trim();
        if rid.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_run_id",
                message: "Workflow run id is required".to_string(),
            });
        }
        if input.note.contains('\0') {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_note",
                message: "Note cannot contain NUL bytes".to_string(),
            });
        }
        let note = input.note.trim().to_string();
        let retry_mode = input
            .retry_session_mode
            .unwrap_or(WorkflowRetrySessionMode::Reuse);

        let mut cache = self.new_session_cache();
        let mut task_cache = TaskStatusCache::default();

        enum CheckpointStep {
            NeedFetch(Vec<String>),
            Done {
                run: Box<WorkflowRun>,
                eff: Option<AdvanceEffects>,
                pending_advance: Option<PendingAdvance>,
                sessions_to_stop: Vec<String>,
            },
        }

        let mut step_result = None;
        for _ in 0..16 {
            let step = {
                let mut guard = self.lock_mu();
                if guard.closed {
                    return Err(WorkflowError::RunnerUnavailable(
                        "Workflow engine is shutting down".to_string(),
                    ));
                }
                let mut run =
                    get_workflow_run(&self.inner.paths, store, rid)?.ok_or_else(|| {
                        WorkflowError::NotFound {
                            code: "workflow_run_not_found",
                            message: format!("Workflow run '{rid}' not found"),
                        }
                    })?;
                if run.status != WorkflowRunStatus::WaitingCheckpoint {
                    return Err(WorkflowError::InvalidTransition {
                        code: "invalid_transition",
                        message: format!(
                            "Workflow run is not waiting at a checkpoint (status='{}')",
                            run.status.as_str()
                        ),
                    });
                }
                let Some(cp_idx) = valid_step_index(&run) else {
                    return Err(WorkflowError::InvalidTransition {
                        code: "invalid_transition",
                        message: format!(
                            "Invalid checkpoint step index {}",
                            run.current_step_index
                        ),
                    });
                };
                if run.steps[cp_idx].spec.kind != WorkflowStepKind::Checkpoint {
                    return Err(WorkflowError::InvalidTransition {
                        code: "invalid_transition",
                        message: format!("Current step {cp_idx} is not a checkpoint"),
                    });
                }

                if input.action != CheckpointDecisionAction::Cancel {
                    let missing = collect_missing_with_ancestors(
                        &cache,
                        &collect_run_session_ids(&run),
                        false,
                    );
                    if !missing.is_empty() {
                        // Drop `guard` at block end and fetch outside `mu`.
                        CheckpointStep::NeedFetch(missing)
                    } else {
                        match input.action {
                            CheckpointDecisionAction::Cancel => unreachable!(),
                            CheckpointDecisionAction::Continue => {
                                {
                                    let cp_step = &mut run.steps[cp_idx];
                                    cp_step.status = WorkflowStepStatus::Completed;
                                    cp_step.note = note.clone();
                                    cp_step.error_message.clear();
                                    cp_step.finished_at_ms = Some(now_ms);
                                }
                                run.current_step_index =
                                    isize::try_from(cp_idx.saturating_add(1)).unwrap_or(isize::MAX);
                                run.status = WorkflowRunStatus::Running;
                                run.pause_reason.clear();
                                run.error_message.clear();
                                run.updated_at_ms = now_ms;
                                upsert_workflow_run(store, &run)?;
                                let outcome = self.advance_run_locked_with_cache(
                                    &mut guard,
                                    store,
                                    &cache,
                                    &mut task_cache,
                                    &mut run,
                                    now_ms,
                                )?;
                                let (eff, pending_advance) =
                                    split_advance_outcome(&run.id, outcome);
                                self.rebuild_auto_approve_sessions_locked(store);
                                CheckpointStep::Done {
                                    run: Box::new(run),
                                    eff,
                                    pending_advance,
                                    sessions_to_stop: Vec::new(),
                                }
                            }
                            CheckpointDecisionAction::Retry => {
                                let specs: Vec<WorkflowStepSpec> =
                                    run.steps.iter().map(|s| s.spec.clone()).collect();
                                let is_dag = !is_legacy_sequential(&specs);
                                let cp_ancestors = if is_dag {
                                    collect_checkpoint_ancestors(&specs, cp_idx)
                                } else {
                                    HashSet::new()
                                };

                                let target_idx = if let Some(explicit_idx) = input.target_step_index
                                {
                                    let invalid = if is_dag {
                                        explicit_idx >= run.steps.len()
                                            || explicit_idx == cp_idx
                                            || run.steps[explicit_idx].spec.kind
                                                != WorkflowStepKind::AgentPrompt
                                            || !cp_ancestors.contains(&explicit_idx)
                                    } else {
                                        explicit_idx >= cp_idx
                                            || run.steps[explicit_idx].spec.kind
                                                != WorkflowStepKind::AgentPrompt
                                    };
                                    if invalid {
                                        return Err(WorkflowError::InvalidInput {
                                            code: "invalid_target_step_index",
                                            message: format!(
                                                "targetStepIndex {explicit_idx} must reference a prior agent_prompt step"
                                            ),
                                        });
                                    }
                                    explicit_idx
                                } else if is_dag {
                                    (0..cp_idx)
                                        .rev()
                                        .find(|&i| {
                                            cp_ancestors.contains(&i)
                                                && run.steps[i].spec.kind
                                                    == WorkflowStepKind::AgentPrompt
                                        })
                                        .or_else(|| {
                                            (0..run.steps.len()).rev().find(|&i| {
                                                cp_ancestors.contains(&i)
                                                    && run.steps[i].spec.kind
                                                        == WorkflowStepKind::AgentPrompt
                                            })
                                        })
                                        .ok_or_else(|| WorkflowError::InvalidInput {
                                            code: "no_retry_target",
                                            message:
                                                "No prior agent_prompt step available to retry"
                                                    .to_string(),
                                        })?
                                } else {
                                    (0..cp_idx)
                                        .rev()
                                        .find(|&i| {
                                            run.steps[i].spec.kind == WorkflowStepKind::AgentPrompt
                                        })
                                        .ok_or_else(|| WorkflowError::InvalidInput {
                                            code: "no_retry_target",
                                            message:
                                                "No prior agent_prompt step available to retry"
                                                    .to_string(),
                                        })?
                                };

                                // Keep target's session_id intact so RetrySessionMode::Reuse continues there.
                                {
                                    let target = &mut run.steps[target_idx];
                                    target.status = WorkflowStepStatus::Pending;
                                    target.pending_retry_note = note.clone();
                                    target.pending_retry_mode = Some(retry_mode);
                                    target.output_summary.clear();
                                    target.error_message.clear();
                                    target.started_at_ms = None;
                                    target.finished_at_ms = None;
                                    if is_dag {
                                        target.merged_into_feature = false;
                                    }
                                }

                                let mut reset_indices = vec![target_idx, cp_idx];
                                if is_dag {
                                    let target_dependents: HashSet<usize> = transitive_dependents(
                                        &specs,
                                        &run.steps[target_idx].spec.id,
                                    )
                                    .into_iter()
                                    .collect();
                                    for mid_idx in 0..run.steps.len() {
                                        if mid_idx != target_idx
                                            && mid_idx != cp_idx
                                            && target_dependents.contains(&mid_idx)
                                            && cp_ancestors.contains(&mid_idx)
                                        {
                                            reset_intermediate_step(&mut run.steps[mid_idx]);
                                            reset_indices.push(mid_idx);
                                        }
                                    }
                                } else {
                                    for mid in &mut run.steps[target_idx.saturating_add(1)..cp_idx]
                                    {
                                        reset_intermediate_step(mid);
                                    }
                                }

                                {
                                    let cp_step = &mut run.steps[cp_idx];
                                    cp_step.status = WorkflowStepStatus::Pending;
                                    if !note.is_empty() {
                                        cp_step.note = note.clone();
                                    }
                                    cp_step.error_message.clear();
                                    cp_step.started_at_ms = None;
                                    cp_step.finished_at_ms = None;
                                }

                                if is_dag {
                                    for idx in reset_indices {
                                        guard.dag_tried_agents.remove(&(run.id.clone(), idx));
                                    }
                                }

                                run.current_step_index = isize::try_from(target_idx).unwrap_or(0);
                                run.status = WorkflowRunStatus::Running;
                                run.pause_reason.clear();
                                run.error_message.clear();
                                run.updated_at_ms = now_ms;
                                upsert_workflow_run(store, &run)?;
                                let outcome = self.advance_run_locked_with_cache(
                                    &mut guard,
                                    store,
                                    &cache,
                                    &mut task_cache,
                                    &mut run,
                                    now_ms,
                                )?;
                                let (eff, pending_advance) =
                                    split_advance_outcome(&run.id, outcome);
                                self.rebuild_auto_approve_sessions_locked(store);
                                CheckpointStep::Done {
                                    run: Box::new(run),
                                    eff,
                                    pending_advance,
                                    sessions_to_stop: Vec::new(),
                                }
                            }
                        }
                    }
                } else {
                    if !note.is_empty() {
                        run.steps[cp_idx].note = note.clone();
                    }
                    let sessions_to_stop = collect_active_run_session_ids(&guard, &run, false);
                    cancel_run_locked(&mut run, now_ms);
                    upsert_workflow_run(store, &run)?;
                    clear_dag_tracking_locked(&mut guard, &run.id);
                    self.rebuild_auto_approve_sessions_locked(store);
                    let cleanup_rid = run.id.clone();
                    let terminal_ev = run_terminal_hook_event(&run, now_ms);
                    CheckpointStep::Done {
                        run: Box::new(run),
                        eff: Some(AdvanceEffects {
                            hook_events: vec![terminal_ev],
                            cleanup_run_ids: vec![cleanup_rid],
                            ..AdvanceEffects::default()
                        }),
                        pending_advance: None,
                        sessions_to_stop,
                    }
                }
            };

            match step {
                CheckpointStep::NeedFetch(missing) => {
                    self.populate_cache(&mut cache, &missing, false);
                }
                CheckpointStep::Done {
                    run,
                    eff,
                    pending_advance,
                    sessions_to_stop,
                } => {
                    step_result = Some((*run, eff, pending_advance, sessions_to_stop));
                    break;
                }
            }
        }

        let (mut run_out, mut eff_opt, pending_advance, sessions_to_stop) = step_result
            .ok_or_else(|| {
                WorkflowError::RunnerUnavailable(
                    "Workflow session resolution retry limit reached".into(),
                )
            })?;

        if !sessions_to_stop.is_empty()
            && let Some(ref runner) = self.inner.runner
        {
            for sid in &sessions_to_stop {
                let _ = runner.stop_session(sid);
            }
        }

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
        if let Some(eff) = eff_opt {
            self.execute_effects(eff);
        }
        Ok(run_out)
    }

    /// Syncs edited feature task fields (title, agent, model, prompt) into any `Failed` or
    /// `Pending` `AgentPrompt` step belonging to `task_id` on a `Paused` workflow run.
    ///
    /// When the step's effective agent changes, clears its previous session and forces
    /// `WorkflowRetrySessionMode::New` so resuming uses the newly selected agent in a fresh
    /// session instead of reusing the exhausted agent's session.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_feature_task_to_paused_run(
        &self,
        run_id: &str,
        task_id: &str,
        title: &str,
        agent_type: Option<crate::models::AgentType>,
        model: &str,
        prompt: &str,
        now_ms: i64,
    ) -> bool {
        let Some(store) = self.inner.settings_store.as_deref() else {
            return false;
        };
        let rid = run_id.trim();
        let tid = task_id.trim();
        if rid.is_empty() || tid.is_empty() {
            return false;
        }
        let changed = {
            let _guard = self.lock_mu();
            let Ok(Some(mut run)) = get_workflow_run(&self.inner.paths, store, rid) else {
                return false;
            };
            if run.status != WorkflowRunStatus::Paused {
                return false;
            }
            let next_agent = agent_type.unwrap_or_else(|| run.default_agent.clone());
            let next_model = model.trim().to_string();
            let next_title =
                super::models::truncate_chars(title.trim(), super::models::MAX_STEP_TITLE_CHARS);
            let mut updated = false;
            for step in &mut run.steps {
                if step.spec.kind != WorkflowStepKind::AgentPrompt
                    || step.spec.task_id.trim() != tid
                    || !matches!(
                        step.status,
                        WorkflowStepStatus::Failed | WorkflowStepStatus::Pending
                    )
                {
                    continue;
                }
                let prev_agent = step
                    .spec
                    .agent_type
                    .clone()
                    .unwrap_or_else(|| run.default_agent.clone());
                step.spec.title = next_title.clone();
                step.spec.agent_type = Some(next_agent.clone());
                step.spec.model = next_model.clone();
                step.spec.prompt = prompt.to_string();
                if next_agent != prev_agent {
                    step.session_id.clear();
                    step.spec.session_mode = Some(WorkflowSessionMode::New);
                    step.spec.target_session_id.clear();
                    step.pending_retry_mode = Some(WorkflowRetrySessionMode::New);
                }
                updated = true;
            }
            if !updated {
                return false;
            }
            run.updated_at_ms = now_ms;
            upsert_workflow_run(store, &run).is_ok()
        };
        if changed {
            self.notify_state_changed();
        }
        changed
    }

    /// Cancels an active workflow run, skipping pending/waiting/running steps and optionally
    /// stopping `current_session_id` outside the mutex.
    pub fn cancel_run(
        &self,
        id: &str,
        input: CancelRunInput,
        now_ms: i64,
    ) -> Result<WorkflowRun, WorkflowError> {
        let store = self.require_store()?;
        let rid = id.trim();
        if rid.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_run_id",
                message: "Workflow run id is required".to_string(),
            });
        }

        let (run_out, sessions_to_stop, wake_sid, terminal_ev) = {
            let mut guard = self.lock_mu();
            let mut run = get_workflow_run(&self.inner.paths, store, rid)?.ok_or_else(|| {
                WorkflowError::NotFound {
                    code: "workflow_run_not_found",
                    message: format!("Workflow run '{rid}' not found"),
                }
            })?;
            if !run.status.is_active() {
                return Err(WorkflowError::InvalidTransition {
                    code: "invalid_transition",
                    message: format!(
                        "Cannot cancel workflow run in status '{}'",
                        run.status.as_str()
                    ),
                });
            }

            let released_sid = run.current_session_id.trim().to_string();
            let sessions_to_stop = if input.stop_active_session {
                collect_active_run_session_ids(&guard, &run, true)
            } else {
                Vec::new()
            };
            let wake_sid =
                (!input.stop_active_session && !released_sid.is_empty()).then_some(released_sid);

            cancel_run_locked(&mut run, now_ms);
            upsert_workflow_run(store, &run)?;
            clear_dag_tracking_locked(&mut guard, &run.id);
            self.rebuild_auto_approve_sessions_locked(store);
            let terminal_ev = run_terminal_hook_event(&run, now_ms);
            (run, sessions_to_stop, wake_sid, terminal_ev)
        };

        // Run is now `Cancelled`: drop workflow uploads not referenced by live sessions.
        self.cleanup_terminal_run_attachments(rid);

        if !sessions_to_stop.is_empty()
            && let Some(ref runner) = self.inner.runner
        {
            for sid in &sessions_to_stop {
                let _ = runner.stop_session(sid);
            }
        }
        self.emit_hook_events(vec![terminal_ev]);
        let wake_eff = if let Some(ref sid) = wake_sid {
            let mut cache = self.new_session_cache();
            let (woke, eff) = self.wake_waiting_target_loop(sid, now_ms, &mut cache);
            woke.then_some(eff)
        } else {
            None
        };
        self.notify_state_changed();
        if let Some(eff) = wake_eff {
            self.execute_effects(eff);
        }
        Ok(run_out)
    }

    /// Replaces the editable tail of `run.steps` starting at `find_editable_step_start_index`.
    pub fn update_run_steps(
        &self,
        id: &str,
        steps: Vec<WorkflowStepSpec>,
        now_ms: i64,
    ) -> Result<WorkflowRun, WorkflowError> {
        let store = self.require_store()?;
        let rid = id.trim();
        if rid.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_run_id",
                message: "Workflow run id is required".to_string(),
            });
        }

        // Phase 1 — brief `mu` snapshot to learn editability and the editable window.
        let (snapshot, editable_start, allow_empty) = {
            let _guard = self.lock_mu();
            let run = get_workflow_run(&self.inner.paths, store, rid)?.ok_or_else(|| {
                WorkflowError::NotFound {
                    code: "workflow_run_not_found",
                    message: format!("Workflow run '{rid}' not found"),
                }
            })?;
            if !is_editable_run_status(run.status) {
                return Err(WorkflowError::InvalidTransition {
                    code: "invalid_transition",
                    message: format!(
                        "Cannot edit steps for workflow run in status '{}'",
                        run.status.as_str()
                    ),
                });
            }
            let start = Self::find_editable_step_start_index(&run);
            (run, start, start > 0)
        };

        // Phase 2 — structural validation + runner attachment resolution OUTSIDE `mu`
        // (runner may touch SQLite/filesystem; `mu` must never be held across it).
        let mut norm_specs = validate_workflow_step_specs(&steps, allow_empty, false, false)?;

        let mut cache = self.new_session_cache();
        let mut warm_ids = collect_spec_target_session_ids(&norm_specs);
        for sid in collect_run_session_ids(&snapshot) {
            append_unique_string(&mut warm_ids, &sid);
        }
        for _ in 0..16 {
            let missing = collect_missing_with_ancestors(&cache, &warm_ids, false);
            if missing.is_empty() {
                break;
            }
            self.populate_cache(&mut cache, &missing, false);
        }

        if cache.has_runner {
            validate_existing_step_guards_from_cache(&cache, &norm_specs)?;
        }

        if norm_specs.iter().any(|sp| !sp.attachments.is_empty())
            && let Some(ref runner) = self.inner.runner
        {
            let mut chain_ws = initial_editable_chain_workspace(&snapshot, editable_start, &cache);
            for spec in norm_specs.iter_mut() {
                let (step_ws, next_chain) = resolve_step_workspace_and_chain(
                    spec,
                    &snapshot.workspace_path,
                    &chain_ws,
                    &cache,
                );
                chain_ws = next_chain;
                if spec.kind == WorkflowStepKind::AgentPrompt && !spec.attachments.is_empty() {
                    spec.attachments = runner.validate_and_normalize_step_attachments(
                        &spec.attachments,
                        &step_ws,
                        Some(rid),
                    )?;
                }
            }
        }

        let mut task_cache = TaskStatusCache::default();
        enum UpdateStepsPhase {
            NeedFetch(Vec<String>),
            Done {
                run: Box<WorkflowRun>,
                eff: Option<AdvanceEffects>,
                pending_advance: Option<PendingAdvance>,
                keep_ids: HashSet<String>,
            },
        }

        let mut step_result = None;
        for _ in 0..16 {
            let phase = {
                let mut guard = self.lock_mu();
                let mut run =
                    get_workflow_run(&self.inner.paths, store, rid)?.ok_or_else(|| {
                        WorkflowError::NotFound {
                            code: "workflow_run_not_found",
                            message: format!("Workflow run '{rid}' not found"),
                        }
                    })?;
                if !is_editable_run_status(run.status) {
                    return Err(WorkflowError::InvalidTransition {
                        code: "invalid_transition",
                        message: format!(
                            "Cannot edit steps for workflow run in status '{}'",
                            run.status.as_str()
                        ),
                    });
                }
                // Re-check edit-window invariants against the pre-validation snapshot;
                // a concurrent edit/project change invalidates the resolved attachments.
                if Self::find_editable_step_start_index(&run) != editable_start
                    || !same_workspace_path(&run.workspace_path, &snapshot.workspace_path)
                {
                    return Err(WorkflowError::Conflict {
                        code: "workflow_run_changed",
                        message: "Workflow run changed while validating step attachments"
                            .to_string(),
                    });
                }

                let should_advance = !run.waiting_target_session_id.trim().is_empty()
                    && isize::try_from(editable_start).unwrap_or(isize::MAX)
                        <= run.current_step_index
                    && run.status == WorkflowRunStatus::Running;

                let mut needed_ids = collect_spec_target_session_ids(&norm_specs);
                if should_advance {
                    for sid in collect_run_session_ids(&run) {
                        append_unique_string(&mut needed_ids, &sid);
                    }
                }
                let missing = collect_missing_with_ancestors(&cache, &needed_ids, false);
                if !missing.is_empty() {
                    UpdateStepsPhase::NeedFetch(missing)
                } else {
                    let mut locked_ids: HashSet<String> = run.steps[..editable_start]
                        .iter()
                        .map(|s| s.spec.id.clone())
                        .collect();
                    for sp in &mut norm_specs {
                        while locked_ids.contains(&sp.id) {
                            sp.id = next_step_id(now_ms);
                        }
                        locked_ids.insert(sp.id.clone());
                    }

                    let mut updated_steps =
                        Vec::with_capacity(editable_start.saturating_add(norm_specs.len()));
                    updated_steps.extend(run.steps[..editable_start].iter().cloned());
                    updated_steps.extend(step_specs_to_runs(&norm_specs));

                    run.steps = updated_steps;
                    run.updated_at_ms = now_ms;

                    if !run.waiting_target_session_id.trim().is_empty()
                        && isize::try_from(editable_start).unwrap_or(isize::MAX)
                            <= run.current_step_index
                    {
                        run.waiting_target_session_id.clear();
                    }

                    // Persist run + (re)bind all referenced uploads atomically.
                    // The nested `Ok(Err(_))` from the bind helper would still COMMIT,
                    // so convert domain errors into an outer `Err` to force rollback.
                    let keep_ids =
                        crate::attachments::collect_upload_ids_from_step_runs(&run.steps);
                    let keep_vec: Vec<String> = keep_ids.iter().cloned().collect();
                    let mut bind_err: Option<crate::attachments::AttachmentError> = None;
                    let persist_res = store.with_transaction(|tx| {
                        upsert_workflow_run_in_tx(tx, &run).map_err(|e| match e {
                            WorkflowError::Storage(se) => se,
                            other => CoreError::Parse(other.to_string()),
                        })?;
                        match crate::attachments::bind_attachments_to_workflow_run_in_tx(
                            tx, rid, &keep_vec,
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

                    let (eff, pending_advance) = if should_advance {
                        let outcome = self.advance_after_event_locked_with_cache(
                            &mut guard,
                            store,
                            &cache,
                            &mut task_cache,
                            &mut run,
                            now_ms,
                        );
                        split_advance_outcome(&run.id, outcome)
                    } else {
                        (None, None)
                    };
                    self.rebuild_auto_approve_sessions_locked(store);
                    UpdateStepsPhase::Done {
                        run: Box::new(run),
                        eff,
                        pending_advance,
                        keep_ids,
                    }
                }
            };

            match phase {
                UpdateStepsPhase::NeedFetch(missing) => {
                    self.populate_cache(&mut cache, &missing, false);
                }
                UpdateStepsPhase::Done {
                    run,
                    eff,
                    pending_advance,
                    keep_ids,
                } => {
                    step_result = Some((*run, eff, pending_advance, keep_ids));
                    break;
                }
            }
        }

        let (mut run_out, mut eff_opt, pending_advance, keep_ids) =
            step_result.ok_or_else(|| {
                WorkflowError::RunnerUnavailable(
                    "Workflow session resolution retry limit reached".into(),
                )
            })?;

        // Delete workflow uploads dropped from the editable tail (outside `mu`).
        // Records still referenced by live sessions or bound sessions are kept.
        let _ = crate::attachments::delete_unbound_workflow_attachments(store, rid, &keep_ids);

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
        if let Some(eff) = eff_opt {
            self.execute_effects(eff);
        }
        Ok(run_out)
    }

    /// Updates the workspace/project of a non-terminal workflow run.
    pub fn update_run_project(
        &self,
        id: &str,
        input: UpdateRunProjectInput,
        now_ms: i64,
    ) -> Result<WorkflowRun, WorkflowError> {
        let store = self.require_store()?;
        let runner = self.require_runner()?;
        let rid = id.trim();
        if rid.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_run_id",
                message: "Workflow run id is required".to_string(),
            });
        }
        let raw_ws = input.workspace_path.trim();
        if raw_ws.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_workspace",
                message: "workspacePath is required".to_string(),
            });
        }
        if input.project_name.contains('\0') || input.node_id.contains('\0') {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_input",
                message: "Workflow fields cannot contain NUL bytes".to_string(),
            });
        }
        let (clean_ws, resolved_proj) = runner.validate_workspace_path(raw_ws)?;
        let project_name = {
            let p = input.project_name.trim();
            if !p.is_empty() {
                p.to_string()
            } else if !resolved_proj.trim().is_empty() {
                resolved_proj.trim().to_string()
            } else {
                path_basename(&clean_ws)
            }
        };
        let node_id = input.node_id.trim().to_string();

        let mut cache = self.new_session_cache();
        let mut task_cache = TaskStatusCache::default();

        enum UpdateProjectPhase {
            NeedFetch(Vec<String>),
            Done {
                run: Box<WorkflowRun>,
                eff: Option<AdvanceEffects>,
                pending_advance: Option<PendingAdvance>,
            },
        }

        let mut step_result = None;
        for _ in 0..16 {
            let phase = {
                let mut guard = self.lock_mu();
                let mut run =
                    get_workflow_run(&self.inner.paths, store, rid)?.ok_or_else(|| {
                        WorkflowError::NotFound {
                            code: "workflow_run_not_found",
                            message: format!("Workflow run '{rid}' not found"),
                        }
                    })?;
                if !is_editable_run_status(run.status) {
                    return Err(WorkflowError::InvalidTransition {
                        code: "invalid_transition",
                        message: format!(
                            "Cannot change project for workflow run in status '{}'",
                            run.status.as_str()
                        ),
                    });
                }

                let workspace_changed = !same_workspace_path(&run.workspace_path, &clean_ws);
                let will_advance = workspace_changed
                    && run.status == WorkflowRunStatus::Running
                    && !run.waiting_current_turn
                    && valid_step_index(&run).is_some_and(|idx| {
                        let st = run.steps[idx].status;
                        st == WorkflowStepStatus::Pending
                            || (!run.waiting_target_session_id.trim().is_empty()
                                && st == WorkflowStepStatus::Waiting)
                    });
                let missing = if will_advance {
                    collect_missing_with_ancestors(&cache, &collect_run_session_ids(&run), false)
                } else {
                    Vec::new()
                };

                if !missing.is_empty() {
                    UpdateProjectPhase::NeedFetch(missing)
                } else {
                    if workspace_changed && !run.waiting_target_session_id.trim().is_empty() {
                        run.waiting_target_session_id.clear();
                        if let Some(idx) = valid_step_index(&run)
                            && run.steps[idx].status == WorkflowStepStatus::Waiting
                        {
                            run.steps[idx].status = WorkflowStepStatus::Pending;
                            run.steps[idx].note.clear();
                        }
                    }

                    run.workspace_path = clean_ws.clone();
                    run.project_name = project_name.clone();
                    if !node_id.is_empty() {
                        run.node_id = node_id.clone();
                    }
                    run.updated_at_ms = now_ms;
                    upsert_workflow_run(store, &run)?;

                    let should_advance = workspace_changed
                        && run.status == WorkflowRunStatus::Running
                        && !run.waiting_current_turn
                        && run.waiting_target_session_id.trim().is_empty()
                        && valid_step_index(&run).is_some_and(|idx| {
                            run.steps[idx].status == WorkflowStepStatus::Pending
                        });
                    let (eff, pending_advance) = if should_advance {
                        let outcome = self.advance_after_event_locked_with_cache(
                            &mut guard,
                            store,
                            &cache,
                            &mut task_cache,
                            &mut run,
                            now_ms,
                        );
                        split_advance_outcome(&run.id, outcome)
                    } else {
                        (None, None)
                    };
                    self.rebuild_auto_approve_sessions_locked(store);
                    UpdateProjectPhase::Done {
                        run: Box::new(run),
                        eff,
                        pending_advance,
                    }
                }
            };

            match phase {
                UpdateProjectPhase::NeedFetch(missing) => {
                    self.populate_cache(&mut cache, &missing, false);
                }
                UpdateProjectPhase::Done {
                    run,
                    eff,
                    pending_advance,
                } => {
                    step_result = Some((*run, eff, pending_advance));
                    break;
                }
            }
        }

        let (mut run_out, mut eff_opt, pending_advance) = step_result.ok_or_else(|| {
            WorkflowError::RunnerUnavailable(
                "Workflow session resolution retry limit reached".into(),
            )
        })?;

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
        if let Some(eff) = eff_opt {
            self.execute_effects(eff);
        }
        Ok(run_out)
    }

    /// Toggles `autoApprove` on an active workflow run and triggers an out-of-lock sweep when enabled.
    pub fn set_run_auto_approve(
        &self,
        id: &str,
        enabled: bool,
        now_ms: i64,
    ) -> Result<WorkflowRun, WorkflowError> {
        let store = self.require_store()?;
        let rid = id.trim();
        if rid.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_run_id",
                message: "Workflow run id is required".to_string(),
            });
        }

        let run = {
            let _guard = self.lock_mu();
            let mut run = get_workflow_run(&self.inner.paths, store, rid)?.ok_or_else(|| {
                WorkflowError::NotFound {
                    code: "workflow_run_not_found",
                    message: format!("Workflow run '{rid}' not found"),
                }
            })?;
            if !run.status.is_active() {
                return Err(WorkflowError::Conflict {
                    code: "workflow_run_not_active",
                    message: format!(
                        "Workflow run '{rid}' is not active (status={})",
                        run.status.as_str()
                    ),
                });
            }
            run.auto_approve = enabled;
            if enabled {
                let cur = run.current_session_id.trim().to_string();
                append_unique_string(&mut run.session_ids, &cur);
            }
            run.updated_at_ms = now_ms;
            upsert_workflow_run(store, &run)?;
            self.rebuild_auto_approve_sessions_locked(store);
            run
        };

        self.notify_state_changed();
        if enabled {
            self.sweep_auto_approve();
        }
        Ok(run)
    }

    /// Deletes a terminal workflow run (rejecting active runs with `Conflict`).
    pub fn delete_run(&self, id: &str, now_ms: i64) -> Result<(), WorkflowError> {
        let store = self.require_store()?;
        let rid = id.trim();
        if rid.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_run_id",
                message: "Workflow run id is required".to_string(),
            });
        }

        {
            let mut guard = self.lock_mu();
            delete_workflow_run(&self.inner.paths, store, rid, now_ms)?;
            guard.in_flight_dispatch.remove(rid);
            self.rebuild_auto_approve_sessions_locked(store);
        }

        // Run row is gone: drop workflow uploads not referenced by live sessions.
        self.cleanup_terminal_run_attachments(rid);

        self.notify_state_changed();
        Ok(())
    }

    /// Removes `.worktrees/ad-*` directories in `workspace_path` that do not belong to any active
    /// workflow run (or run with live in-flight/finalizing DAG entries).
    ///
    /// Releases `WorkflowEngine::mu` before running any git worktree cleanup command.
    pub fn cleanup_inactive_dag_worktrees(
        &self,
        workspace_path: &Path,
    ) -> Result<usize, WorkflowError> {
        let store = self.require_store()?;
        if workspace_path.as_os_str().is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_workspace",
                message: "Workspace path is required".to_string(),
            });
        }

        let active_run_ids: HashSet<String> = {
            let guard = self.lock_mu();
            let mut ids: HashSet<String> = list_workflow_runs(&self.inner.paths, store)?
                .into_iter()
                .filter(|run| run.status.is_active())
                .map(|run| run.id)
                .collect();
            for (rid, _) in guard.dag_in_flight.keys() {
                ids.insert(rid.clone());
            }
            for (rid, _) in &guard.dag_finalizing {
                ids.insert(rid.clone());
            }
            ids
        };

        Ok(crate::worktree::cleanup_orphan_worktrees(
            workspace_path,
            &active_run_ids,
        )?)
    }
}

/// Resolves the workspace path of `session_id` from the runner cache,
/// falling back to `fallback` when the session or its workspace is unknown.
fn session_workspace_from_cache(
    cache: &RunnerSessionCache,
    session_id: &str,
    fallback: &str,
) -> String {
    let sid = session_id.trim();
    if sid.is_empty() {
        return fallback.to_string();
    }
    cache
        .get_session(sid)
        .map(|sess| sess.workspace_path.trim().to_string())
        .filter(|ws| !ws.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// Computes the workspace that the first editable step of `run` would dispatch
/// into: the workspace of the session the editable region continues (last
/// executed step's session, else `current_session_id`), else `run.workspace_path`.
fn initial_editable_chain_workspace(
    run: &WorkflowRun,
    editable_start: usize,
    cache: &RunnerSessionCache,
) -> String {
    let preserved = editable_start.min(run.steps.len());
    for step in run.steps[..preserved].iter().rev() {
        if !step.session_id.trim().is_empty() {
            return session_workspace_from_cache(cache, &step.session_id, &run.workspace_path);
        }
    }
    if !run.current_session_id.trim().is_empty() {
        return session_workspace_from_cache(cache, &run.current_session_id, &run.workspace_path);
    }
    run.workspace_path.clone()
}

/// Returns `(dispatch_workspace, next_chain_workspace)` for an editable step.
/// `Existing` steps resolve `@` attachments against their target session's
/// workspace; chained `Continue` steps inherit the workspace of the session
/// they continue; `New`/`NewSub` steps always use the run workspace.
fn resolve_step_workspace_and_chain(
    spec: &WorkflowStepSpec,
    run_workspace: &str,
    chain_workspace: &str,
    cache: &RunnerSessionCache,
) -> (String, String) {
    if spec.kind != WorkflowStepKind::AgentPrompt {
        return (run_workspace.to_string(), chain_workspace.to_string());
    }
    match spec.session_mode.unwrap_or(WorkflowSessionMode::Continue) {
        WorkflowSessionMode::Existing => {
            let ws = session_workspace_from_cache(cache, &spec.target_session_id, run_workspace);
            (ws.clone(), ws)
        }
        WorkflowSessionMode::New | WorkflowSessionMode::NewSub => {
            (run_workspace.to_string(), run_workspace.to_string())
        }
        WorkflowSessionMode::Continue => (chain_workspace.to_string(), chain_workspace.to_string()),
    }
}

fn is_editable_run_status(status: WorkflowRunStatus) -> bool {
    matches!(
        status,
        WorkflowRunStatus::Running
            | WorkflowRunStatus::WaitingCheckpoint
            | WorkflowRunStatus::Paused
            | WorkflowRunStatus::Failed
    )
}

fn collect_active_run_session_ids(
    guard: &EngineState,
    run: &WorkflowRun,
    include_current_session: bool,
) -> Vec<String> {
    let mut ids = Vec::new();
    if include_current_session {
        append_unique_string(&mut ids, &run.current_session_id);
    }
    for ((rid, _), dispatch) in &guard.dag_in_flight {
        if rid == &run.id {
            append_unique_string(&mut ids, &dispatch.session_id);
        }
    }
    for step in &run.steps {
        if step.status == WorkflowStepStatus::Running {
            append_unique_string(&mut ids, &step.session_id);
        }
    }
    ids
}

fn clear_dag_tracking_locked(guard: &mut EngineState, run_id: &str) {
    guard.in_flight_dispatch.remove(run_id);
    guard.dag_in_flight.retain(|(rid, _), _| rid != run_id);
    guard.dag_finalizing.retain(|(rid, _)| rid != run_id);
    guard.dag_merge_locks.remove(run_id);
    guard.dag_tried_agents.retain(|(rid, _), _| rid != run_id);
}

fn collect_checkpoint_ancestors(specs: &[WorkflowStepSpec], cp_idx: usize) -> HashSet<usize> {
    let mut id_to_index = HashMap::with_capacity(specs.len());
    for (idx, spec) in specs.iter().enumerate() {
        let id = spec.id.trim();
        if !id.is_empty() {
            id_to_index.entry(id).or_insert(idx);
        }
    }

    let mut ancestors = HashSet::new();
    let mut queue = VecDeque::from([cp_idx]);
    while let Some(node) = queue.pop_front() {
        for raw_dep in &specs[node].depends_on {
            if let Some(&parent_idx) = id_to_index.get(raw_dep.trim())
                && parent_idx != cp_idx
                && ancestors.insert(parent_idx)
            {
                queue.push_back(parent_idx);
            }
        }
    }
    ancestors
}

fn reset_intermediate_step(mid: &mut WorkflowStepRun) {
    mid.status = WorkflowStepStatus::Pending;
    mid.session_id.clear();
    mid.rendered_prompt.clear();
    mid.output_summary.clear();
    mid.note.clear();
    mid.error_message.clear();
    mid.pending_retry_note.clear();
    mid.pending_retry_mode = None;
    mid.started_at_ms = None;
    mid.finished_at_ms = None;
    mid.merged_into_feature = false;
}

fn cancel_run_locked(run: &mut WorkflowRun, now_ms: i64) {
    for step in &mut run.steps {
        if matches!(
            step.status,
            WorkflowStepStatus::Pending | WorkflowStepStatus::Waiting | WorkflowStepStatus::Running
        ) {
            step.status = WorkflowStepStatus::Skipped;
            step.finished_at_ms = Some(now_ms);
            step.pending_retry_note.clear();
            step.pending_retry_mode = None;
        }
    }
    run.waiting_current_turn = false;
    run.waiting_target_session_id.clear();
    run.status = WorkflowRunStatus::Cancelled;
    run.pause_reason.clear();
    run.updated_at_ms = now_ms;
    run.finished_at_ms = Some(now_ms);
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use rusqlite::Connection;

    use super::*;
    use crate::models::AgentType;
    use crate::settings_store::SettingsStore;
    use crate::workflow::engine::{
        InFlightDispatch, WorkflowEngineConfig, WorkflowSendPromptParams, WorkflowSessionRef,
        WorkflowSessionRunner, WorkflowStartSessionParams,
    };
    use crate::workflow::models::{ExecutionPolicy, WorkflowStepRun};
    use crate::workspace::WorkspacePaths;

    const TEST_NOW_MS: i64 = 1_700_000_100_000;
    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct ControlsTestEnv {
        dir: PathBuf,
        paths: WorkspacePaths,
        store: Arc<SettingsStore>,
    }

    impl ControlsTestEnv {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-wf-controls-{label}-{}-{seq}",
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

    impl Drop for ControlsTestEnv {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[derive(Clone, Default)]
    struct RecordingStopRunner {
        stopped: Arc<Mutex<Vec<String>>>,
        engine_slot: Arc<Mutex<Option<WorkflowEngine>>>,
    }

    impl RecordingStopRunner {
        fn stopped(&self) -> Vec<String> {
            self.stopped.lock().unwrap().clone()
        }

        fn set_engine(&self, engine: WorkflowEngine) {
            *self.engine_slot.lock().unwrap() = Some(engine);
        }
    }

    impl WorkflowSessionRunner for RecordingStopRunner {
        fn validate_workspace_path(
            &self,
            raw_path: &str,
        ) -> Result<(String, String), WorkflowError> {
            let trimmed = raw_path.trim().trim_end_matches('/');
            let name = path_basename(trimmed);
            Ok((trimmed.to_string(), name))
        }

        fn get_session(&self, _session_id: &str) -> Option<WorkflowSessionRef> {
            None
        }

        fn is_session_busy(&self, _session_id: &str) -> bool {
            false
        }

        fn extract_session_output(&self, _session_id: &str) -> String {
            String::new()
        }

        fn start_new_session(
            &self,
            _params: WorkflowStartSessionParams,
        ) -> Result<String, WorkflowError> {
            Ok("new-session".to_string())
        }

        fn send_prompt(&self, _params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
            Ok(())
        }

        fn stop_session(&self, session_id: &str) -> bool {
            // Re-enter engine lock to prove `mu` is unlocked during `stop_session`.
            if let Some(engine) = self.engine_slot.lock().unwrap().clone() {
                let _guard = engine.lock_mu();
            }
            self.stopped.lock().unwrap().push(session_id.to_string());
            true
        }
    }

    fn make_engine(env: &ControlsTestEnv, runner: Arc<RecordingStopRunner>) -> WorkflowEngine {
        let engine = WorkflowEngine::new(WorkflowEngineConfig {
            paths: env.paths.clone(),
            settings_store: Some(Arc::clone(&env.store)),
            runner: Some(runner.clone()),
            notifier: None,
            node_id: "local".to_string(),
        });
        runner.set_engine(engine.clone());
        engine
    }

    fn make_step(
        id: &str,
        kind: WorkflowStepKind,
        depends_on: &[&str],
        status: WorkflowStepStatus,
    ) -> WorkflowStepRun {
        WorkflowStepRun {
            spec: WorkflowStepSpec {
                id: id.to_string(),
                title: id.to_string(),
                kind,
                depends_on: depends_on.iter().map(|s| (*s).to_string()).collect(),
                ..Default::default()
            },
            status,
            ..Default::default()
        }
    }

    #[test]
    fn control_payloads_deserialize_defaults_aliases_and_reject_missing_checkpoint_action() {
        let resume_empty: ResumeRunInput = serde_json::from_str("{}").unwrap();
        assert_eq!(resume_empty.action, ResumeRunAction::Retry);
        assert_eq!(resume_empty.retry_session_mode, None);
        assert!(resume_empty.note.is_empty());

        let resume_skip: ResumeRunInput = serde_json::from_str(
            r#"{"action":"SKIP","retrySessionMode":"NEW","note":"skip broken"}"#,
        )
        .unwrap();
        assert_eq!(resume_skip.action, ResumeRunAction::Skip);
        assert_eq!(
            resume_skip.retry_session_mode,
            Some(WorkflowRetrySessionMode::New)
        );
        assert_eq!(resume_skip.note, "skip broken");

        let cp_alias: CheckpointDecisionInput = serde_json::from_str(
            r#"{"decision":"Retry","targetStepIndex":1,"retrySessionMode":"reuse","note":"check"}"#,
        )
        .unwrap();
        assert_eq!(cp_alias.action, CheckpointDecisionAction::Retry);
        assert_eq!(cp_alias.target_step_index, Some(1));
        assert_eq!(
            cp_alias.retry_session_mode,
            Some(WorkflowRetrySessionMode::Reuse)
        );
        assert_eq!(cp_alias.note, "check");

        assert!(serde_json::from_str::<CheckpointDecisionInput>("{}").is_err());

        let cancel_empty: CancelRunInput = serde_json::from_str("{}").unwrap();
        assert!(!cancel_empty.stop_active_session);
    }

    #[test]
    fn test_cancel_dag_run_clears_tracking_maps_and_stops_all_in_flight_sessions() {
        let env = ControlsTestEnv::new("cancel-dag");
        let runner = Arc::new(RecordingStopRunner::default());
        let engine = make_engine(&env, runner.clone());

        let mut step_a = make_step(
            "a",
            WorkflowStepKind::AgentPrompt,
            &[],
            WorkflowStepStatus::Running,
        );
        step_a.session_id = "sess-a".to_string();
        let mut step_b = make_step(
            "b",
            WorkflowStepKind::AgentPrompt,
            &[],
            WorkflowStepStatus::Running,
        );
        step_b.session_id = "sess-b".to_string();
        let step_c = make_step(
            "c",
            WorkflowStepKind::AgentPrompt,
            &["a", "b"],
            WorkflowStepStatus::Pending,
        );

        let run = WorkflowRun {
            id: "run-dag-1".to_string(),
            name: "Cancel DAG".to_string(),
            node_id: "local".to_string(),
            workspace_path: env.dir.to_string_lossy().to_string(),
            status: WorkflowRunStatus::Running,
            current_session_id: "sess-a".to_string(),
            steps: vec![step_a, step_b, step_c],
            created_at_ms: TEST_NOW_MS,
            updated_at_ms: TEST_NOW_MS,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &run).unwrap();

        {
            let mut guard = engine.lock_mu();
            guard.dag_in_flight.insert(
                (run.id.clone(), 0),
                InFlightDispatch {
                    step_index: 0,
                    seq: 1,
                    session_id: "sess-a".to_string(),
                    is_feature_planning: false,
                    early_completed: false,
                    early_completed_output: None,
                    early_completed_raw_output: None,
                    early_stopped: false,
                    early_error: None,
                },
            );
            guard.dag_in_flight.insert(
                (run.id.clone(), 1),
                InFlightDispatch {
                    step_index: 1,
                    seq: 2,
                    session_id: "sess-in-flight-only".to_string(),
                    is_feature_planning: false,
                    early_completed: false,
                    early_completed_output: None,
                    early_completed_raw_output: None,
                    early_stopped: false,
                    early_error: None,
                },
            );
            guard.dag_finalizing.insert((run.id.clone(), 0));
            guard
                .dag_merge_locks
                .insert(run.id.clone(), Arc::new(Mutex::new(())));
            guard
                .dag_tried_agents
                .insert((run.id.clone(), 0), vec![AgentType::Antigravity]);

            // Unrelated run entries must survive cancel of `run-dag-1`.
            guard.dag_in_flight.insert(
                ("run-other".to_string(), 0),
                InFlightDispatch {
                    step_index: 0,
                    seq: 3,
                    session_id: "sess-other".to_string(),
                    is_feature_planning: false,
                    early_completed: false,
                    early_completed_output: None,
                    early_completed_raw_output: None,
                    early_stopped: false,
                    early_error: None,
                },
            );
            guard.dag_finalizing.insert(("run-other".to_string(), 0));
            guard
                .dag_merge_locks
                .insert("run-other".to_string(), Arc::new(Mutex::new(())));
            guard
                .dag_tried_agents
                .insert(("run-other".to_string(), 0), vec![AgentType::OpenCode]);
        }

        let cancelled = engine
            .cancel_run(
                &run.id,
                CancelRunInput {
                    stop_active_session: true,
                },
                TEST_NOW_MS + 1_000,
            )
            .unwrap();
        assert_eq!(cancelled.status, WorkflowRunStatus::Cancelled);

        let stopped: HashSet<String> = runner.stopped().into_iter().collect();
        let expected: HashSet<String> = ["sess-a", "sess-b", "sess-in-flight-only"]
            .into_iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(stopped, expected);

        let guard = engine.lock_mu();
        assert!(!guard.dag_in_flight.keys().any(|(r, _)| r == &run.id));
        assert!(!guard.dag_finalizing.iter().any(|(r, _)| r == &run.id));
        assert!(!guard.dag_merge_locks.contains_key(&run.id));
        assert!(!guard.dag_tried_agents.keys().any(|(r, _)| r == &run.id));

        assert!(
            guard
                .dag_in_flight
                .contains_key(&("run-other".to_string(), 0))
        );
        assert!(guard.dag_finalizing.contains(&("run-other".to_string(), 0)));
        assert!(guard.dag_merge_locks.contains_key("run-other"));
        assert!(
            guard
                .dag_tried_agents
                .contains_key(&("run-other".to_string(), 0))
        );
        drop(guard);
        engine.shutdown();
    }

    #[test]
    fn test_checkpoint_retry_in_dag_preserves_unrelated_parallel_branch() {
        let env = ControlsTestEnv::new("cp-retry-dag");
        let runner = Arc::new(RecordingStopRunner::default());
        let engine = make_engine(&env, runner);

        let mut step_a = make_step(
            "a",
            WorkflowStepKind::AgentPrompt,
            &[],
            WorkflowStepStatus::Completed,
        );
        step_a.spec.worktree_isolated = true;
        step_a.session_id = "sess-a".to_string();
        step_a.output_summary = "out-a".to_string();
        step_a.merged_into_feature = true;

        // Place unrelated parallel branches between `target_idx` (0) and `cp_idx` (4).
        let mut step_b_done = make_step(
            "b_done",
            WorkflowStepKind::AgentPrompt,
            &[],
            WorkflowStepStatus::Completed,
        );
        step_b_done.spec.worktree_isolated = true;
        step_b_done.session_id = "sess-b-done".to_string();
        step_b_done.output_summary = "out-b-done".to_string();
        step_b_done.merged_into_feature = true;

        let mut step_b_running = make_step(
            "b_running",
            WorkflowStepKind::AgentPrompt,
            &[],
            WorkflowStepStatus::Running,
        );
        step_b_running.session_id = "sess-b-run".to_string();
        step_b_running.output_summary = "partial-b".to_string();

        let mut step_a_mid = make_step(
            "a_mid",
            WorkflowStepKind::AgentPrompt,
            &["a"],
            WorkflowStepStatus::Completed,
        );
        step_a_mid.spec.worktree_isolated = true;
        step_a_mid.session_id = "sess-a-mid".to_string();
        step_a_mid.output_summary = "out-a-mid".to_string();
        step_a_mid.merged_into_feature = true;

        let step_a_cp = make_step(
            "a_cp",
            WorkflowStepKind::Checkpoint,
            &["a_mid"],
            WorkflowStepStatus::Waiting,
        );
        let step_after = make_step(
            "after",
            WorkflowStepKind::AgentPrompt,
            &["a_cp"],
            WorkflowStepStatus::Pending,
        );

        let run = WorkflowRun {
            id: "run-dag-cp".to_string(),
            name: "DAG Checkpoint Retry".to_string(),
            node_id: "local".to_string(),
            workspace_path: env.dir.to_string_lossy().to_string(),
            status: WorkflowRunStatus::WaitingCheckpoint,
            current_step_index: 4,
            execution_policy: ExecutionPolicy {
                max_concurrency: 1,
                ..Default::default()
            },
            steps: vec![
                step_a,
                step_b_done,
                step_b_running,
                step_a_mid,
                step_a_cp,
                step_after,
            ],
            created_at_ms: TEST_NOW_MS,
            updated_at_ms: TEST_NOW_MS,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &run).unwrap();

        let retried = engine
            .decide_checkpoint(
                &run.id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Retry,
                    target_step_index: Some(0),
                    retry_session_mode: Some(WorkflowRetrySessionMode::Reuse),
                    note: "redo branch a".to_string(),
                },
                TEST_NOW_MS + 1_000,
            )
            .unwrap();

        // Target step `a` reset while preserving session_id for Reuse.
        assert_eq!(retried.steps[0].status, WorkflowStepStatus::Pending);
        assert_eq!(retried.steps[0].session_id, "sess-a");
        assert_eq!(retried.steps[0].pending_retry_note, "redo branch a");
        assert!(!retried.steps[0].merged_into_feature);

        // Unrelated parallel branches `b_done` and `b_running` MUST remain untouched.
        assert_eq!(retried.steps[1].status, WorkflowStepStatus::Completed);
        assert_eq!(retried.steps[1].session_id, "sess-b-done");
        assert_eq!(retried.steps[1].output_summary, "out-b-done");
        assert!(retried.steps[1].merged_into_feature);

        assert_eq!(retried.steps[2].status, WorkflowStepStatus::Running);
        assert_eq!(retried.steps[2].session_id, "sess-b-run");
        assert_eq!(retried.steps[2].output_summary, "partial-b");

        // Dependent intermediate step `a_mid` and checkpoint `a_cp` are reset.
        assert_eq!(retried.steps[3].status, WorkflowStepStatus::Pending);
        assert!(retried.steps[3].session_id.is_empty());
        assert!(retried.steps[3].output_summary.is_empty());
        assert!(!retried.steps[3].merged_into_feature);

        assert_eq!(retried.steps[4].status, WorkflowStepStatus::Pending);
        assert_eq!(retried.steps[4].note, "redo branch a");

        // Downstream step `after` stays Pending.
        assert_eq!(retried.steps[5].status, WorkflowStepStatus::Pending);

        engine.shutdown();
    }

    #[test]
    fn test_decide_checkpoint_cancel_stops_active_dag_sessions_and_clears_maps() {
        let env = ControlsTestEnv::new("cp-cancel-dag");
        let runner = Arc::new(RecordingStopRunner::default());
        let engine = make_engine(&env, runner.clone());

        let mut step_a = make_step(
            "a",
            WorkflowStepKind::AgentPrompt,
            &[],
            WorkflowStepStatus::Completed,
        );
        step_a.session_id = "sess-a-done".to_string();
        let step_a_cp = make_step(
            "a_cp",
            WorkflowStepKind::Checkpoint,
            &["a"],
            WorkflowStepStatus::Waiting,
        );
        let mut step_b = make_step(
            "b",
            WorkflowStepKind::AgentPrompt,
            &[],
            WorkflowStepStatus::Running,
        );
        step_b.session_id = "sess-b-running".to_string();

        let run = WorkflowRun {
            id: "run-dag-cp-cancel".to_string(),
            name: "DAG Checkpoint Cancel".to_string(),
            node_id: "local".to_string(),
            workspace_path: env.dir.to_string_lossy().to_string(),
            status: WorkflowRunStatus::WaitingCheckpoint,
            current_step_index: 1,
            current_session_id: "sess-a-done".to_string(),
            steps: vec![step_a, step_a_cp, step_b],
            created_at_ms: TEST_NOW_MS,
            updated_at_ms: TEST_NOW_MS,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &run).unwrap();

        {
            let mut guard = engine.lock_mu();
            guard.dag_in_flight.insert(
                (run.id.clone(), 2),
                InFlightDispatch {
                    step_index: 2,
                    seq: 1,
                    session_id: "sess-in-flight".to_string(),
                    is_feature_planning: false,
                    early_completed: false,
                    early_completed_output: None,
                    early_completed_raw_output: None,
                    early_stopped: false,
                    early_error: None,
                },
            );
            guard.dag_finalizing.insert((run.id.clone(), 2));
            guard
                .dag_merge_locks
                .insert(run.id.clone(), Arc::new(Mutex::new(())));
            guard
                .dag_tried_agents
                .insert((run.id.clone(), 2), vec![AgentType::Antigravity]);
        }

        let cancelled = engine
            .decide_checkpoint(
                &run.id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Cancel,
                    note: "stop now".to_string(),
                    ..Default::default()
                },
                TEST_NOW_MS + 1_000,
            )
            .unwrap();
        assert_eq!(cancelled.status, WorkflowRunStatus::Cancelled);
        assert_eq!(cancelled.steps[1].note, "stop now");

        let stopped: HashSet<String> = runner.stopped().into_iter().collect();
        let expected: HashSet<String> = ["sess-b-running", "sess-in-flight"]
            .into_iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(stopped, expected);

        let guard = engine.lock_mu();
        assert!(!guard.dag_in_flight.keys().any(|(r, _)| r == &run.id));
        assert!(!guard.dag_finalizing.iter().any(|(r, _)| r == &run.id));
        assert!(!guard.dag_merge_locks.contains_key(&run.id));
        assert!(!guard.dag_tried_agents.keys().any(|(r, _)| r == &run.id));
        drop(guard);
        engine.shutdown();
    }

    #[test]
    fn test_checkpoint_retry_in_dag_default_target_picks_branch_ancestor() {
        let env = ControlsTestEnv::new("cp-retry-default-dag");
        let runner = Arc::new(RecordingStopRunner::default());
        let engine = make_engine(&env, runner);

        let mut step_a = make_step(
            "a",
            WorkflowStepKind::AgentPrompt,
            &[],
            WorkflowStepStatus::Completed,
        );
        step_a.session_id = "sess-a".to_string();
        step_a.output_summary = "out-a".to_string();

        let mut step_b = make_step(
            "b",
            WorkflowStepKind::AgentPrompt,
            &[],
            WorkflowStepStatus::Running,
        );
        step_b.session_id = "sess-b".to_string();
        step_b.output_summary = "partial-b".to_string();

        let step_cp = make_step(
            "a_cp",
            WorkflowStepKind::Checkpoint,
            &["a"],
            WorkflowStepStatus::Waiting,
        );

        let run = WorkflowRun {
            id: "run-dag-default-retry".to_string(),
            name: "DAG Default Retry Target".to_string(),
            node_id: "local".to_string(),
            workspace_path: env.dir.to_string_lossy().to_string(),
            status: WorkflowRunStatus::WaitingCheckpoint,
            current_step_index: 2,
            execution_policy: ExecutionPolicy {
                max_concurrency: 1,
                ..Default::default()
            },
            steps: vec![step_a, step_b, step_cp],
            created_at_ms: TEST_NOW_MS,
            updated_at_ms: TEST_NOW_MS,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &run).unwrap();

        let retried = engine
            .decide_checkpoint(
                &run.id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Retry,
                    target_step_index: None,
                    note: "retry ancestor".to_string(),
                    ..Default::default()
                },
                TEST_NOW_MS + 1_000,
            )
            .unwrap();

        assert_eq!(retried.current_step_index, 0);
        assert_eq!(retried.steps[0].status, WorkflowStepStatus::Pending);
        assert_eq!(retried.steps[0].pending_retry_note, "retry ancestor");
        assert_eq!(retried.steps[1].status, WorkflowStepStatus::Running);
        assert_eq!(retried.steps[1].session_id, "sess-b");
        assert_eq!(retried.steps[1].output_summary, "partial-b");
        assert_eq!(retried.steps[2].status, WorkflowStepStatus::Pending);
        engine.shutdown();
    }

    #[test]
    fn test_cleanup_inactive_dag_worktrees_removes_only_inactive_runs() {
        let env = ControlsTestEnv::new("cleanup-wt");
        let runner = Arc::new(RecordingStopRunner::default());
        let engine = make_engine(&env, runner);

        let active_run = WorkflowRun {
            id: "run-active".to_string(),
            name: "Active".to_string(),
            node_id: "local".to_string(),
            workspace_path: env.dir.to_string_lossy().to_string(),
            status: WorkflowRunStatus::Running,
            created_at_ms: TEST_NOW_MS,
            updated_at_ms: TEST_NOW_MS,
            ..Default::default()
        };
        let done_run = WorkflowRun {
            id: "run-done".to_string(),
            name: "Done".to_string(),
            node_id: "local".to_string(),
            workspace_path: env.dir.to_string_lossy().to_string(),
            status: WorkflowRunStatus::Completed,
            created_at_ms: TEST_NOW_MS,
            updated_at_ms: TEST_NOW_MS,
            finished_at_ms: Some(TEST_NOW_MS),
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &active_run).unwrap();
        upsert_workflow_run(&env.store, &done_run).unwrap();
        engine
            .lock_mu()
            .dag_finalizing
            .insert(("run-finalizing".to_string(), 0));

        let wt_root = env.dir.join(crate::worktree::WORKTREE_DIR_NAME);
        let active_dir = wt_root.join("ad-run-active-a");
        let finalizing_dir = wt_root.join("ad-run-finalizing-a");
        let done_dir = wt_root.join("ad-run-done-a");
        let orphan_dir = wt_root.join("ad-run-orphan-a");
        let user_dir = wt_root.join("manual-user-worktree");
        for dir in [
            &active_dir,
            &finalizing_dir,
            &done_dir,
            &orphan_dir,
            &user_dir,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }

        let removed = engine.cleanup_inactive_dag_worktrees(&env.dir).unwrap();
        assert_eq!(removed, 2);
        assert!(active_dir.exists());
        assert!(finalizing_dir.exists());
        assert!(!done_dir.exists());
        assert!(!orphan_dir.exists());
        assert!(user_dir.exists());

        engine.shutdown();
    }

    #[test]
    fn reconcile_on_startup_marks_stale_parallel_dag_steps_failed_on_running_and_failed_runs() {
        let env = ControlsTestEnv::new("reconcile-dag-stale");
        let runner = Arc::new(RecordingStopRunner::default());
        let engine = make_engine(&env, runner);

        let mk_dag_step =
            |id: &str, deps: Vec<&str>, status: WorkflowStepStatus, sid: &str| WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: id.to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    title: id.to_string(),
                    prompt: "do work".to_string(),
                    depends_on: deps.into_iter().map(str::to_string).collect(),
                    ..Default::default()
                },
                status,
                session_id: sid.to_string(),
                ..Default::default()
            };

        let running_dag = WorkflowRun {
            id: "run-dag-running".to_string(),
            workspace_path: env.dir.to_string_lossy().to_string(),
            status: WorkflowRunStatus::Running,
            current_step_index: 2,
            steps: vec![
                mk_dag_step("a", vec![], WorkflowStepStatus::Running, "sess-a"),
                mk_dag_step("b", vec![], WorkflowStepStatus::Running, "sess-b"),
                mk_dag_step("c", vec!["a", "b"], WorkflowStepStatus::Pending, ""),
            ],
            created_at_ms: TEST_NOW_MS,
            updated_at_ms: TEST_NOW_MS,
            ..Default::default()
        };
        let failed_dag = WorkflowRun {
            id: "run-dag-failed".to_string(),
            workspace_path: env.dir.to_string_lossy().to_string(),
            status: WorkflowRunStatus::Failed,
            current_step_index: 1,
            error_message: "rate limited".to_string(),
            steps: vec![
                mk_dag_step("x", vec![], WorkflowStepStatus::Running, "sess-x"),
                mk_dag_step("y", vec![], WorkflowStepStatus::Failed, "sess-y"),
                mk_dag_step("z", vec!["x"], WorkflowStepStatus::Pending, ""),
            ],
            created_at_ms: TEST_NOW_MS,
            updated_at_ms: TEST_NOW_MS,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &running_dag).unwrap();
        upsert_workflow_run(&env.store, &failed_dag).unwrap();

        engine.reconcile_on_startup();

        let after_running = get_workflow_run(&env.paths, &env.store, "run-dag-running")
            .unwrap()
            .unwrap();
        assert_eq!(after_running.status, WorkflowRunStatus::Paused);
        assert_eq!(after_running.steps[0].status, WorkflowStepStatus::Failed);
        assert_eq!(after_running.steps[0].error_message, ERR_MSG_SERVER_RESTART);
        assert_eq!(after_running.steps[1].status, WorkflowStepStatus::Failed);
        assert_eq!(after_running.steps[1].error_message, ERR_MSG_SERVER_RESTART);
        assert_eq!(after_running.steps[2].status, WorkflowStepStatus::Pending);

        let after_failed = get_workflow_run(&env.paths, &env.store, "run-dag-failed")
            .unwrap()
            .unwrap();
        assert_eq!(after_failed.status, WorkflowRunStatus::Failed);
        assert_eq!(after_failed.steps[0].status, WorkflowStepStatus::Failed);
        assert_eq!(after_failed.steps[0].error_message, ERR_MSG_SERVER_RESTART);
        assert_eq!(after_failed.steps[1].status, WorkflowStepStatus::Failed);
        assert_eq!(after_failed.steps[2].status, WorkflowStepStatus::Pending);

        engine.shutdown();
    }

    #[test]
    fn dag_session_completed_on_failed_run_marks_running_step_completed_without_advancing() {
        let env = ControlsTestEnv::new("dag-complete-failed-run");
        let runner = Arc::new(RecordingStopRunner::default());
        let engine = make_engine(&env, runner);

        let mk_dag_step =
            |id: &str, deps: Vec<&str>, status: WorkflowStepStatus, sid: &str| WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: id.to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    title: id.to_string(),
                    prompt: "do work".to_string(),
                    depends_on: deps.into_iter().map(str::to_string).collect(),
                    ..Default::default()
                },
                status,
                session_id: sid.to_string(),
                ..Default::default()
            };

        let failed_dag = WorkflowRun {
            id: "run-dag-failed-complete".to_string(),
            workspace_path: env.dir.to_string_lossy().to_string(),
            status: WorkflowRunStatus::Failed,
            current_step_index: 1,
            error_message: "rate limited".to_string(),
            steps: vec![
                mk_dag_step("x", vec![], WorkflowStepStatus::Running, "sess-done"),
                mk_dag_step("y", vec![], WorkflowStepStatus::Failed, "sess-y"),
                mk_dag_step("z", vec!["x"], WorkflowStepStatus::Pending, ""),
            ],
            created_at_ms: TEST_NOW_MS,
            updated_at_ms: TEST_NOW_MS,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &failed_dag).unwrap();

        let handled = engine.handle_session_completed("sess-done", TEST_NOW_MS + 1_000);
        assert!(handled);

        let after = get_workflow_run(&env.paths, &env.store, "run-dag-failed-complete")
            .unwrap()
            .unwrap();
        assert_eq!(after.status, WorkflowRunStatus::Failed);
        assert_eq!(after.steps[0].status, WorkflowStepStatus::Completed);
        assert!(after.steps[0].finished_at_ms.is_some());
        assert_eq!(after.steps[2].status, WorkflowStepStatus::Pending);

        engine.shutdown();
    }
}
