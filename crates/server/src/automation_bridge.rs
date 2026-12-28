//! Adapts the embedded server's workflow bridge types (`ServerWorkflowRunner` /
//! `ServerWorkflowNotifier`) to the `AutomationSessionRunner` / `AutomationNotifier`
//! traits consumed by `agent_desk_core::automation::AutomationEngine`.

use std::path::Path;

use agent_desk_core::auto_approve::AutoApproveScope;
use agent_desk_core::automation::{
    AutomationError, AutomationNotifier, AutomationPushAlert, AutomationSessionRunner,
};
use agent_desk_core::models::AgentType;
use agent_desk_core::notifications::{
    NewNotificationInput, NotificationKind, NotificationSeverity, NotificationTarget,
};
use agent_desk_core::workflow::{WorkflowError, WorkflowSessionRef, WorkflowSessionRunner};

use crate::live::WsServerMessage;
use crate::notifications::{split_prefixed_body, trimmed_non_empty};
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

/// Builds a normalized [`NewNotificationInput`] for an automation run alert.
pub(crate) fn build_automation_notification_input(
    alert: &AutomationPushAlert,
    now_ms: i64,
) -> NewNotificationInput {
    let severity = if alert.is_error {
        NotificationSeverity::Error
    } else {
        NotificationSeverity::Success
    };
    let title = trimmed_non_empty(&alert.title).unwrap_or_else(|| {
        if alert.is_error {
            "Automation failed".to_string()
        } else {
            "Automation completed".to_string()
        }
    });
    let (subtitle, mut body) = split_prefixed_body(&alert.job_name, &alert.body);
    if subtitle.is_none() && body.is_empty() {
        body = NotificationKind::AutomationStatus
            .default_body()
            .to_string();
    }

    let job_id = alert.job_id.trim();
    let run_id = trimmed_non_empty(&alert.run_id);
    let session_id = trimmed_non_empty(&alert.session_id);
    let target = (!job_id.is_empty() || run_id.is_some() || session_id.is_some()).then(|| {
        NotificationTarget::AutomationJob {
            job_id: job_id.to_string(),
            run_id: run_id.clone(),
            session_id,
        }
    });

    let prefix = if alert.is_error {
        "auto-err"
    } else {
        "auto-done"
    };
    let dedupe_key = if let Some(ref rid) = run_id {
        Some(format!("{prefix}:{rid}"))
    } else if !job_id.is_empty() {
        Some(format!("{prefix}:{job_id}"))
    } else {
        trimmed_non_empty(&alert.tag)
    };

    NewNotificationInput {
        kind: NotificationKind::AutomationStatus,
        severity: Some(severity),
        title,
        subtitle,
        body,
        project_name: trimmed_non_empty(&alert.project_name),
        target,
        dedupe_key,
        created_at_ms: Some(now_ms),
    }
}

impl AutomationNotifier for ServerWorkflowNotifier {
    fn on_state_changed(&self) {
        emit_metadata_resync_parts(&self.ws_tx, &self.ui_event_tx);
    }

    fn on_push(&self, alert: AutomationPushAlert) {
        let now_ms = now_epoch_ms();
        self.notifications
            .publish(build_automation_notification_input(&alert, now_ms), now_ms);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, RwLock, mpsc};

    use agent_desk_core::acp::{AcpConfig, AgentRuntime};
    use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveManager};
    use agent_desk_core::notifications::{NotificationListFilter, NotificationPreferencesPatch};
    use agent_desk_core::settings_store::SettingsStore;
    use agent_desk_core::workspace::WorkspacePaths;
    use tokio::sync::{broadcast, mpsc as tokio_mpsc};

    use crate::hook_bridge::HookBridge;
    use crate::live::ServerLiveState;
    use crate::notifications::ServerNotificationHub;
    use crate::push::PushPayload;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn automation_on_push_routes_typed_targets_dedupes_and_respects_preferences() {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-auto-bridge-notif-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&dir)));
        let acp = Arc::new(acp);
        let (ws_tx, mut ws_rx) = broadcast::channel(16);
        let (ui_tx, ui_rx) = mpsc::channel();
        let ui_event_tx = Arc::new(Mutex::new(vec![ui_tx]));
        let (push_tx, mut push_rx) = tokio_mpsc::unbounded_channel::<PushPayload>();
        let notifications = Arc::new(ServerNotificationHub::new(
            Some(Arc::clone(&store)),
            ws_tx.clone(),
            Arc::clone(&ui_event_tx),
            Some(push_tx),
        ));
        let notifier = ServerWorkflowNotifier {
            paths: WorkspacePaths::from_home(&dir),
            settings_store: Some(Arc::clone(&store)),
            acp: Arc::clone(&acp),
            auto_approve: Arc::new(AutoApproveManager::new(AutoApproveConfig::default())),
            hook_bridge: Arc::new(HookBridge::new(false)),
            live: Arc::new(RwLock::new(ServerLiveState::default())),
            ws_tx,
            ui_event_tx,
            notifications: Arc::clone(&notifications),
        };

        let ok_alert = AutomationPushAlert {
            title: "Automation completed • Demo".to_string(),
            body: "Nightly check — Ran workflow".to_string(),
            tag: "aut-done-run-1".to_string(),
            url: "/#/workflows?tab=schedules".to_string(),
            kind: "done".to_string(),
            session_id: "sess-a1".to_string(),
            job_id: "job-1".to_string(),
            run_id: "run-1".to_string(),
            job_name: "Nightly check".to_string(),
            project_name: "Demo".to_string(),
            is_error: false,
        };
        let err_alert = AutomationPushAlert {
            title: "Automation failed • Demo".to_string(),
            body: "Nightly check — Exit code 1".to_string(),
            tag: "aut-err-run-2".to_string(),
            url: "/#/workflows?tab=schedules".to_string(),
            kind: "error".to_string(),
            session_id: String::new(),
            job_id: "job-1".to_string(),
            run_id: "run-2".to_string(),
            job_name: "Nightly check".to_string(),
            project_name: "Demo".to_string(),
            is_error: true,
        };

        AutomationNotifier::on_push(&notifier, ok_alert.clone());
        AutomationNotifier::on_push(&notifier, err_alert);
        // Immediate duplicate of run-1 is suppressed by TTL dedupe.
        AutomationNotifier::on_push(&notifier, ok_alert);

        let rows = notifications
            .list(&NotificationListFilter::default())
            .unwrap();
        assert_eq!(rows.len(), 2);
        let ok_row = rows
            .iter()
            .find(|r| r.dedupe_key.as_deref() == Some("auto-done:run-1"))
            .unwrap();
        assert_eq!(ok_row.kind, NotificationKind::AutomationStatus);
        assert_eq!(ok_row.severity, NotificationSeverity::Success);
        assert_eq!(ok_row.subtitle.as_deref(), Some("Nightly check"));
        assert_eq!(ok_row.body, "Ran workflow");
        assert_eq!(
            ok_row.target,
            Some(NotificationTarget::AutomationJob {
                job_id: "job-1".to_string(),
                run_id: Some("run-1".to_string()),
                session_id: Some("sess-a1".to_string()),
            })
        );
        let err_row = rows
            .iter()
            .find(|r| r.dedupe_key.as_deref() == Some("auto-err:run-2"))
            .unwrap();
        assert_eq!(err_row.severity, NotificationSeverity::Error);
        assert_eq!(err_row.body, "Exit code 1");
        assert_eq!(
            err_row.target,
            Some(NotificationTarget::AutomationJob {
                job_id: "job-1".to_string(),
                run_id: Some("run-2".to_string()),
                session_id: None,
            })
        );

        let mut pushes = Vec::new();
        while let Ok(p) = push_rx.try_recv() {
            pushes.push(p);
        }
        assert_eq!(pushes.len(), 2);
        while ws_rx.try_recv().is_ok() {}
        while ui_rx.try_recv().is_ok() {}

        // Disabling automation_status suppresses DB, WS, UI, and Push.
        notifications
            .update_preferences(&NotificationPreferencesPatch {
                automation_status: Some(false),
                ..Default::default()
            })
            .unwrap();
        let _ = ws_rx.try_recv();
        let _ = ui_rx.try_recv();

        AutomationNotifier::on_push(
            &notifier,
            AutomationPushAlert {
                run_id: "run-3".to_string(),
                job_id: "job-1".to_string(),
                job_name: "Nightly check".to_string(),
                is_error: false,
                ..Default::default()
            },
        );
        assert_eq!(notifications.unread_count().unwrap(), 2);
        assert!(ws_rx.try_recv().is_err());
        assert!(ui_rx.try_recv().is_err());
        assert!(push_rx.try_recv().is_err());

        acp.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
