use std::collections::HashMap;

use agent_desk_core::acp::PendingPermissionInfo;
use agent_desk_core::desktop_notifications::{
    DesktopNotificationAction, DesktopNotificationEvent, DesktopNotificationPermission,
    DesktopNotificationSettings, DesktopNotificationSettingsPatch,
};

/// Display badge state for the Settings → Notifications desktop status pill.
// Wired in Settings → Notifications UI (Task 5)
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopNotificationBadge {
    Active,
    PermissionNeeded,
    Blocked,
    DevMode,
    Off,
}

/// Settings sidebar dot indicator state for the Notifications tab.
// Wired in Settings → Notifications UI (Task 5)
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopNavDotState {
    Positive,
    Warning,
    Muted,
}

/// Pure desktop notification state stored on `WorkspaceState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopNotificationState {
    pub settings: DesktopNotificationSettings,
    pub permission: DesktopNotificationPermission,
    pub last_error: Option<String>,
    pub last_notice: Option<String>,
    suppressed_queued_done: HashMap<String, usize>,
}

impl Default for DesktopNotificationState {
    fn default() -> Self {
        Self::new(
            DesktopNotificationSettings::default(),
            DesktopNotificationPermission::Unavailable,
        )
    }
}

impl DesktopNotificationState {
    /// Creates desktop notification state hydrated with persisted settings and live permission.
    pub fn new(
        settings: DesktopNotificationSettings,
        permission: DesktopNotificationPermission,
    ) -> Self {
        Self {
            settings,
            permission,
            last_error: None,
            last_notice: None,
            suppressed_queued_done: HashMap::new(),
        }
    }

    /// Computes the status pill badge for the Desktop (macOS) section.
    // Wired in Settings → Notifications UI (Task 5)
    #[allow(dead_code)]
    pub fn badge(&self) -> DesktopNotificationBadge {
        if !self.settings.enabled {
            return DesktopNotificationBadge::Off;
        }
        match self.permission {
            DesktopNotificationPermission::Authorized
            | DesktopNotificationPermission::Provisional => DesktopNotificationBadge::Active,
            DesktopNotificationPermission::NotDetermined => {
                DesktopNotificationBadge::PermissionNeeded
            }
            DesktopNotificationPermission::Denied => DesktopNotificationBadge::Blocked,
            DesktopNotificationPermission::DevFallback => DesktopNotificationBadge::DevMode,
            DesktopNotificationPermission::Unavailable => DesktopNotificationBadge::Off,
        }
    }

    /// Computes the Settings sidebar status dot combining desktop and mobile readiness.
    // Wired in Settings → Notifications UI (Task 5)
    #[allow(dead_code)]
    pub fn nav_dot(&self, server_online: bool) -> DesktopNavDotState {
        if self.settings.enabled && self.permission == DesktopNotificationPermission::Denied {
            return DesktopNavDotState::Warning;
        }
        if (self.settings.enabled && self.permission != DesktopNotificationPermission::Unavailable)
            || server_online
        {
            return DesktopNavDotState::Positive;
        }
        DesktopNavDotState::Muted
    }

    /// Merges a partial settings patch into `self.settings` and returns the updated copy.
    // Wired in Settings → Notifications UI (Task 5)
    #[allow(dead_code)]
    pub fn apply_patch(
        &mut self,
        patch: &DesktopNotificationSettingsPatch,
    ) -> DesktopNotificationSettings {
        self.settings = self.settings.apply_patch(patch);
        self.settings.clone()
    }

    /// Applies a backend action and returns `Some(session_id)` when a notification was clicked.
    pub fn apply_action(&mut self, action: &DesktopNotificationAction) -> Option<String> {
        match action {
            DesktopNotificationAction::PermissionUpdated(permission) => {
                self.permission = *permission;
                if matches!(
                    permission,
                    DesktopNotificationPermission::Authorized
                        | DesktopNotificationPermission::Provisional
                        | DesktopNotificationPermission::DevFallback
                ) {
                    self.last_error = None;
                }
                None
            }
            DesktopNotificationAction::Clicked { session_id } => {
                let trimmed = session_id.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            DesktopNotificationAction::DeliveryFailed { message } => {
                self.last_notice = None;
                self.last_error = Some(message.clone());
                None
            }
        }
    }

    /// Records a clean turn completion suppressed because a queued follow-up prompt started.
    pub fn record_queued_done_suppression(&mut self, session_id: &str) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        let entry = self
            .suppressed_queued_done
            .entry(sid.to_string())
            .or_insert(0);
        *entry = entry.saturating_add(1);
    }

    /// Consumes one pending queued-done suppression entry for `session_id`, if present.
    pub fn consume_queued_done_suppression(&mut self, session_id: &str) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        if let Some(count) = self.suppressed_queued_done.get_mut(sid) {
            if *count > 1 {
                *count = count.saturating_sub(1);
            } else {
                self.suppressed_queued_done.remove(sid);
            }
            true
        } else {
            false
        }
    }
}

/// Builds a done or error notification event for a coding agent turn completion.
pub fn build_turn_notification_event(
    session_id: &str,
    session_title: &str,
    project_name: &str,
    error: Option<&str>,
    summary: Option<&str>,
) -> DesktopNotificationEvent {
    if let Some(err) = error {
        DesktopNotificationEvent::AgentError {
            session_id: session_id.to_string(),
            session_title: session_title.to_string(),
            project_name: project_name.to_string(),
            error: err.to_string(),
        }
    } else {
        DesktopNotificationEvent::AgentDone {
            session_id: session_id.to_string(),
            session_title: session_title.to_string(),
            project_name: project_name.to_string(),
            summary: summary.map(str::to_string),
        }
    }
}

/// Builds a permission-request notification event, routing subagents to their root session.
pub fn build_permission_notification_event(
    perm: &PendingPermissionInfo,
    session_title: &str,
    project_name: &str,
) -> DesktopNotificationEvent {
    let command_preview = {
        let trimmed = perm.summary.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };
    DesktopNotificationEvent::PermissionRequested {
        session_id: perm.effective_session_id().to_string(),
        perm_id: perm.id.clone(),
        session_title: session_title.to_string(),
        project_name: project_name.to_string(),
        tool_name: perm.tool_name.clone(),
        command_preview,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ChatViewMode, WorkspaceState};
    use agent_desk_core::desktop_notifications::plan_desktop_notification;
    use agent_desk_core::models::{Session, WorkspaceSnapshot};

    fn make_test_session(id: &str, project_name: &str) -> Session {
        Session {
            id: id.to_string(),
            project_name: project_name.to_string(),
            title: format!("Title {id}"),
            ..Session::default()
        }
    }

    #[test]
    fn state_badge_and_nav_dot_cover_all_permission_and_server_combinations() {
        let mut st = DesktopNotificationState::new(
            DesktopNotificationSettings::default(),
            DesktopNotificationPermission::Authorized,
        );
        assert_eq!(st.badge(), DesktopNotificationBadge::Active);
        assert_eq!(st.nav_dot(false), DesktopNavDotState::Positive);

        st.permission = DesktopNotificationPermission::Denied;
        assert_eq!(st.badge(), DesktopNotificationBadge::Blocked);
        assert_eq!(st.nav_dot(true), DesktopNavDotState::Warning);

        st.permission = DesktopNotificationPermission::NotDetermined;
        assert_eq!(st.badge(), DesktopNotificationBadge::PermissionNeeded);
        assert_eq!(st.nav_dot(false), DesktopNavDotState::Positive);

        st.permission = DesktopNotificationPermission::DevFallback;
        assert_eq!(st.badge(), DesktopNotificationBadge::DevMode);

        st.apply_patch(&DesktopNotificationSettingsPatch {
            enabled: Some(false),
            ..Default::default()
        });
        assert_eq!(st.badge(), DesktopNotificationBadge::Off);
        assert_eq!(st.nav_dot(false), DesktopNavDotState::Muted);
        assert_eq!(st.nav_dot(true), DesktopNavDotState::Positive); // Mobile Web Push still ready
    }

    #[test]
    fn queued_done_suppression_consumes_clean_done_only_and_never_swallows_error() {
        let mut st = DesktopNotificationState::new(
            DesktopNotificationSettings::default(),
            DesktopNotificationPermission::Authorized,
        );
        st.record_queued_done_suppression("s-1");
        assert!(st.consume_queued_done_suppression("s-1"));
        assert!(!st.consume_queued_done_suppression("s-1"));

        // Plan for an error event is never gated by queued-done suppression.
        let err_event = build_turn_notification_event("s-1", "Task", "repo", Some("failed"), None);
        let payload = plan_desktop_notification(&st.settings, &err_event, false).unwrap();
        assert_eq!(payload.identifier, "err-s-1");
    }

    #[test]
    fn permission_notification_resolves_subagent_to_root_session_and_click_navigates_to_chat() {
        let perm = PendingPermissionInfo {
            id: "perm-7".into(),
            session_id: "sub-1".into(),
            tool_name: "Bash".into(),
            summary: "cargo test".into(),
            args_json: "{}".into(),
            created_at_ms: 1_000,
            questions: Vec::new(),
            parent_session_id: Some("root-1".into()),
            subagent_name: Some("worker".into()),
        };
        let ev = build_permission_notification_event(&perm, "Root Task", "agent-desk");
        let payload =
            plan_desktop_notification(&DesktopNotificationSettings::default(), &ev, false).unwrap();
        assert_eq!(payload.session_id.as_deref(), Some("root-1"));
        assert_eq!(payload.identifier, "perm-perm-7");
        assert_eq!(payload.body, "Bash: cargo test");

        // Verify WorkspaceState click target clears filters and switches ChatViewMode::Workflows -> Chat.
        let mut ws = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![make_test_session("root-1", "agent-desk")],
            ..Default::default()
        });
        ws.chat_view_mode = ChatViewMode::Workflows;
        ws.selected_project = Some("other-project".into());
        ws.select_session_from_spotlight("root-1");
        assert_eq!(ws.chat_view_mode, ChatViewMode::Chat);
        assert_eq!(ws.selected_session_id.as_deref(), Some("root-1"));
    }

    #[test]
    fn apply_action_handles_permission_delivery_error_and_clicked_session() {
        let mut st = DesktopNotificationState::new(
            DesktopNotificationSettings::default(),
            DesktopNotificationPermission::NotDetermined,
        );
        st.last_notice = Some("Test sent.".into());

        assert_eq!(
            st.apply_action(&DesktopNotificationAction::DeliveryFailed {
                message: "Blocked".into(),
            }),
            None
        );
        assert_eq!(st.last_error.as_deref(), Some("Blocked"));
        assert_eq!(st.last_notice, None);

        assert_eq!(
            st.apply_action(&DesktopNotificationAction::PermissionUpdated(
                DesktopNotificationPermission::Authorized,
            )),
            None
        );
        assert_eq!(st.permission, DesktopNotificationPermission::Authorized);
        assert_eq!(st.last_error, None);

        assert_eq!(
            st.apply_action(&DesktopNotificationAction::Clicked {
                session_id: "root-42".into(),
            }),
            Some("root-42".into())
        );
        assert_eq!(
            st.apply_action(&DesktopNotificationAction::Clicked {
                session_id: "   ".into(),
            }),
            None
        );
    }

    #[test]
    fn session_title_and_project_checks_snapshot_then_synthetic_sessions() {
        let mut ws = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![make_test_session("s-snap", "repo-a")],
            ..Default::default()
        });
        ws.synthetic_sessions
            .insert("s-synth".into(), make_test_session("s-synth", "repo-b"));

        assert_eq!(
            ws.session_title_and_project("s-snap"),
            ("Title s-snap".to_string(), "repo-a".to_string())
        );
        assert_eq!(
            ws.session_title_and_project("s-synth"),
            ("Title s-synth".to_string(), "repo-b".to_string())
        );
        assert_eq!(
            ws.session_title_and_project("s-missing"),
            (String::new(), String::new())
        );
    }
}
