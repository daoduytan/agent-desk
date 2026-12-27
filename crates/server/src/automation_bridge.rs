//! Adapts the embedded server's workflow bridge types (`ServerWorkflowRunner` /
//! `ServerWorkflowNotifier`) to the `AutomationSessionRunner` / `AutomationNotifier`
//! traits consumed by `agent_desk_core::automation::AutomationEngine`.

use std::path::Path;

use agent_desk_core::auto_approve::AutoApproveScope;
use agent_desk_core::automation::{
    AutomationError, AutomationNotifier, AutomationPushAlert, AutomationSessionRunner,
};
use agent_desk_core::models::AgentType;
use agent_desk_core::workflow::{WorkflowError, WorkflowSessionRef, WorkflowSessionRunner};

use crate::live::WsServerMessage;
use crate::push::PushPayload;
use crate::routes::{
    ServerUiEvent, canonical_workspace_matches_project, collect_session_projects_for_auto_approve,
    emit_metadata_resync_parts, emit_ui_event_to, load_merged_snapshot_blocking, now_epoch_ms,
    sweep_pending_permissions_for_auto_approve,
};
use crate::workflow_bridge::{ServerWorkflowNotifier, ServerWorkflowRunner};

/// Maps [`WorkflowError`] onto the equivalent [`AutomationError`] variant so session
/// runner failures surface through the automation engine's own error type.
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

impl AutomationSessionRunner for ServerWorkflowRunner {
    fn validate_workspace_path(&self, raw_path: &str) -> Result<(String, String), AutomationError> {
        <Self as WorkflowSessionRunner>::validate_workspace_path(self, raw_path)
            .map_err(map_workflow_error)
    }

    fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
        <Self as WorkflowSessionRunner>::get_session(self, session_id)
    }

    fn resolve_group_for_workspace(
        &self,
        group_id: &str,
        workspace_path: &str,
        project_name: &str,
    ) -> Result<Option<String>, AutomationError> {
        let gid = group_id.trim();
        if gid.is_empty() {
            return Ok(None);
        }
        let (meta, _overrides) = load_merged_snapshot_blocking(
            &self.paths,
            self.settings_store.as_deref(),
            &self.live,
            now_epoch_ms(),
        )
        .map_err(AutomationError::Storage)?;
        let Some(group) = meta.snapshot.groups.iter().find(|group| group.id == gid) else {
            return Ok(None);
        };
        let group_name = group.name.trim();
        if group_name.is_empty() {
            return Ok(None);
        }

        let canonical_ws = {
            let trimmed = workspace_path.trim();
            if trimmed.is_empty() || trimmed.contains('\0') {
                None
            } else {
                std::fs::canonicalize(Path::new(trimmed)).ok()
            }
        };
        let trimmed_project = project_name.trim();
        let project_matches = meta
            .snapshot
            .projects
            .iter()
            .filter(|proj| proj.id == group.project_id)
            .any(|proj| {
                canonical_ws
                    .as_ref()
                    .is_some_and(|canon| canonical_workspace_matches_project(canon, proj))
                    || (!trimmed_project.is_empty()
                        && proj.name.trim().eq_ignore_ascii_case(trimmed_project))
            });
        if !project_matches {
            return Ok(None);
        }
        Ok(Some(group_name.to_string()))
    }

    fn start_new_session(
        &self,
        agent_type: AgentType,
        workspace_path: &str,
        prompt: String,
        session_title: Option<String>,
        group_id: Option<String>,
    ) -> Result<String, AutomationError> {
        <Self as WorkflowSessionRunner>::start_new_session(
            self,
            agent_desk_core::workflow::WorkflowStartSessionParams {
                workflow_run_id: String::new(),
                agent_type,
                workspace_path: workspace_path.to_string(),
                prompt,
                attachments: Vec::new(),
                model: None,
                hidden_context: None,
                session_title,
                parent_session_id: None,
                group_id,
                worktree: None,
            },
        )
        .map_err(map_workflow_error)
    }

    fn send_prompt(
        &self,
        session_id: &str,
        workspace_path: &str,
        prompt: String,
    ) -> Result<(), AutomationError> {
        <Self as WorkflowSessionRunner>::send_prompt(
            self,
            agent_desk_core::workflow::WorkflowSendPromptParams {
                workflow_run_id: String::new(),
                session_id: session_id.to_string(),
                workspace_path: workspace_path.to_string(),
                prompt,
                attachments: Vec::new(),
                model: None,
                hidden_context: None,
            },
        )
        .map_err(map_workflow_error)
    }
}

impl AutomationNotifier for ServerWorkflowNotifier {
    fn on_state_changed(&self) {
        emit_metadata_resync_parts(&self.ws_tx, &self.ui_event_tx);
    }

    fn on_push(&self, alert: AutomationPushAlert) {
        if let Some(ref tx) = self.push_tx {
            let _ = tx.send(PushPayload {
                title: alert.title,
                body: alert.body,
                tag: alert.tag,
                url: alert.url,
                kind: alert.kind,
                session_id: alert.session_id,
            });
        }
    }

    fn on_session_auto_approve(&self, session_id: &str, enabled: bool, persist: bool) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        if persist && let Some(store) = self.settings_store.as_deref() {
            match self.auto_approve.set_scope_persisted(
                AutoApproveScope::Session,
                Some(sid),
                enabled,
                Some(store),
            ) {
                Ok(cfg) => {
                    let _ = self.ws_tx.send(WsServerMessage::AutoApproveChanged {
                        auto_approve: cfg.clone(),
                    });
                    emit_ui_event_to(&self.ui_event_tx, ServerUiEvent::AutoApproveChanged(cfg));
                }
                Err(err) => {
                    eprintln!(
                        "[agent-desk-server] warning: failed to persist automation auto-approve for {sid}: {err}"
                    );
                }
            }
        }
        if enabled {
            let effective_cfg = self.auto_approve.effective_config();
            let session_projects = collect_session_projects_for_auto_approve(
                &self.paths,
                self.settings_store.as_deref(),
                &self.live,
                now_epoch_ms(),
            );
            let _ = sweep_pending_permissions_for_auto_approve(
                &self.acp,
                &self.hook_bridge,
                &self.live,
                &self.ws_tx,
                &self.ui_event_tx,
                &effective_cfg,
                &session_projects,
            );
        }
    }
}
