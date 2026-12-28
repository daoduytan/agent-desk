use std::collections::HashMap;

use agent_desk_core::acp::PendingPermissionInfo;
use agent_desk_core::desktop_notifications::{
    DesktopNotificationAction, DesktopNotificationClickTarget, DesktopNotificationEvent,
    DesktopNotificationPermission, DesktopNotificationSettings, DesktopNotificationSettingsPatch,
    decode_notification_click_target,
};
use agent_desk_core::notifications::NotificationPreferences;

/// Display badge state for the Settings → Notifications desktop status pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopNotificationBadge {
    Active,
    PermissionNeeded,
    Blocked,
    DevMode,
    Off,
}

/// Settings sidebar dot indicator state for the Notifications tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopNavDotState {
    Positive,
    Warning,
    Muted,
}

const SAVE_ERROR_PREFIX: &str = "Failed to save notification settings: ";

/// Pure desktop notification state stored on `WorkspaceState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopNotificationState {
    pub settings: DesktopNotificationSettings,
    pub permission: DesktopNotificationPermission,
    pub last_error: Option<String>,
    pub last_notice: Option<String>,
    suppressed_queued_done: HashMap<String, i32>,
    paired_turn_notify_consumed: HashMap<String, usize>,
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
            paired_turn_notify_consumed: HashMap::new(),
        }
    }

    /// Computes the status pill badge for the Desktop (macOS) section.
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

    /// Computes the Settings sidebar status dot combining Tier-1 master preferences,
    /// desktop (macOS) permission, and mobile server readiness.
    pub fn nav_dot(
        &self,
        preferences: &NotificationPreferences,
        server_online: bool,
    ) -> DesktopNavDotState {
        if !preferences.enabled {
            return DesktopNavDotState::Muted;
        }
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
    pub fn apply_patch(
        &mut self,
        patch: &DesktopNotificationSettingsPatch,
    ) -> DesktopNotificationSettings {
        self.settings = self.settings.apply_patch(patch);
        self.settings.clone()
    }

    /// Records a settings persistence error and clears any prior success notice.
    pub fn set_save_error(&mut self, err: impl std::fmt::Display) {
        self.last_notice = None;
        self.last_error = Some(format!("{SAVE_ERROR_PREFIX}{err}"));
    }

    /// Clears a prior settings persistence error without erasing unrelated delivery errors.
    pub fn clear_save_error(&mut self) {
        if self
            .last_error
            .as_deref()
            .is_some_and(|msg| msg.starts_with(SAVE_ERROR_PREFIX))
        {
            self.last_error = None;
        }
    }

    /// Updates notice/error feedback for a test notification based on permission status.
    /// Returns `true` when the caller should invoke `deliver`.
    pub fn prepare_test_notification_feedback(&mut self) -> bool {
        match self.permission {
            DesktopNotificationPermission::Authorized
            | DesktopNotificationPermission::Provisional => {
                self.last_error = None;
                self.last_notice = Some("Test notification sent.".to_string());
                true
            }
            DesktopNotificationPermission::DevFallback => {
                self.last_error = None;
                self.last_notice = Some("Sent via macOS dev fallback (osascript).".to_string());
                true
            }
            DesktopNotificationPermission::NotDetermined => {
                self.last_error = None;
                self.last_notice = Some(
                    "Permission prompt requested — allow notifications to receive the test alert."
                        .to_string(),
                );
                true
            }
            DesktopNotificationPermission::Denied => {
                self.last_notice = None;
                self.clear_save_error();
                true
            }
            DesktopNotificationPermission::Unavailable => {
                self.last_notice = None;
                self.last_error =
                    Some("Desktop notifications are unavailable on this platform.".to_string());
                false
            }
        }
    }

    /// Applies a backend action and returns `Some(session_id)` when a notification was clicked.
    pub fn apply_action(&mut self, action: &DesktopNotificationAction) -> Option<String> {
        match action {
            DesktopNotificationAction::PermissionUpdated(permission) => {
                self.permission = *permission;
                match permission {
                    DesktopNotificationPermission::Authorized
                    | DesktopNotificationPermission::Provisional
                    | DesktopNotificationPermission::DevFallback => {
                        self.last_error = None;
                    }
                    DesktopNotificationPermission::Denied
                    | DesktopNotificationPermission::Unavailable => {
                        self.last_notice = None;
                    }
                    DesktopNotificationPermission::NotDetermined => {}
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
    /// Uses a signed balance so an early suppression recorded by `server_ui_rx` (`-1`)
    /// cancels cleanly back to `0` when `acp_rx` arrives afterward.
    pub fn record_queued_done_suppression(&mut self, session_id: &str) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        let next = self
            .suppressed_queued_done
            .get(sid)
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        if next == 0 {
            self.suppressed_queued_done.remove(sid);
        } else {
            self.suppressed_queued_done.insert(sid.to_string(), next);
        }
    }

    /// Consumes one pending queued-done suppression entry for `session_id`, if present.
    /// When `has_unprocessed_queued_followup` is `true` and the balance is non-positive,
    /// decrements the balance (e.g., to `-1`) to suppress an `AgentTurnNotify` that raced
    /// ahead of `acp_rx` `TurnCompleted`.
    pub fn consume_queued_done_suppression(
        &mut self,
        session_id: &str,
        has_unprocessed_queued_followup: bool,
    ) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        let balance = self.suppressed_queued_done.get(sid).copied().unwrap_or(0);
        if balance > 0 || has_unprocessed_queued_followup {
            let next = balance.saturating_sub(1);
            if next == 0 {
                self.suppressed_queued_done.remove(sid);
            } else {
                self.suppressed_queued_done.insert(sid.to_string(), next);
            }
            true
        } else {
            false
        }
    }

    /// Consumes queued-done suppression when `ServerUiEvent::NotificationCreated`
    /// arrives for a `SessionDone` notification, recording a pairing token so the
    /// following `ServerUiEvent::AgentTurnNotify` does not double-decrement.
    pub fn consume_queued_done_suppression_for_notification(
        &mut self,
        session_id: &str,
        has_unprocessed_queued_followup: bool,
    ) -> bool {
        if !self.consume_queued_done_suppression(session_id, has_unprocessed_queued_followup) {
            return false;
        }
        let sid = session_id.trim();
        if !sid.is_empty() {
            let entry = self
                .paired_turn_notify_consumed
                .entry(sid.to_string())
                .or_insert(0);
            *entry = entry.saturating_add(1);
        }
        true
    }

    /// Reconciles `suppressed_queued_done` when `ServerUiEvent::AgentTurnNotify`
    /// arrives. If `NotificationCreated` already consumed suppression for this
    /// turn, consumes only the pairing token; otherwise consumes from
    /// `suppressed_queued_done` so server-suppressed queued turns settle back to `0`.
    pub fn reconcile_agent_turn_notify_suppression(
        &mut self,
        session_id: &str,
        has_unprocessed_queued_followup: bool,
    ) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        if let Some(count) = self.paired_turn_notify_consumed.get_mut(sid)
            && *count > 0
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.paired_turn_notify_consumed.remove(sid);
            }
            return;
        }
        let _ = self.consume_queued_done_suppression(sid, has_unprocessed_queued_followup);
    }
}

/// Decodes a desktop notification click payload (`notif:<id>` or legacy raw `<session_id>`).
pub fn decode_desktop_notification_click_target(
    raw: &str,
) -> Option<DesktopNotificationClickTarget> {
    decode_notification_click_target(raw)
}

/// Builds a done or error notification event for a coding agent turn completion.
#[allow(dead_code)]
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
#[allow(dead_code)]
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
        let enabled_prefs = NotificationPreferences::default();
        let disabled_prefs = NotificationPreferences {
            enabled: false,
            ..NotificationPreferences::default()
        };

        let mut st = DesktopNotificationState::new(
            DesktopNotificationSettings::default(),
            DesktopNotificationPermission::Authorized,
        );
        assert_eq!(st.badge(), DesktopNotificationBadge::Active);
        assert_eq!(
            st.nav_dot(&enabled_prefs, false),
            DesktopNavDotState::Positive
        );

        st.permission = DesktopNotificationPermission::Denied;
        assert_eq!(st.badge(), DesktopNotificationBadge::Blocked);
        assert_eq!(
            st.nav_dot(&enabled_prefs, true),
            DesktopNavDotState::Warning
        );

        st.permission = DesktopNotificationPermission::NotDetermined;
        assert_eq!(st.badge(), DesktopNotificationBadge::PermissionNeeded);
        assert_eq!(
            st.nav_dot(&enabled_prefs, false),
            DesktopNavDotState::Positive
        );

        st.permission = DesktopNotificationPermission::DevFallback;
        assert_eq!(st.badge(), DesktopNotificationBadge::DevMode);

        st.apply_patch(&DesktopNotificationSettingsPatch {
            enabled: Some(false),
            ..Default::default()
        });
        assert_eq!(st.badge(), DesktopNotificationBadge::Off);
        assert_eq!(st.nav_dot(&enabled_prefs, false), DesktopNavDotState::Muted);
        assert_eq!(
            st.nav_dot(&enabled_prefs, true),
            DesktopNavDotState::Positive
        ); // Mobile Web Push still ready

        // Tier-1 master switch off always yields Muted regardless of desktop settings, permission, or server state.
        let all_permissions = [
            DesktopNotificationPermission::Authorized,
            DesktopNotificationPermission::Denied,
            DesktopNotificationPermission::NotDetermined,
            DesktopNotificationPermission::Provisional,
            DesktopNotificationPermission::DevFallback,
            DesktopNotificationPermission::Unavailable,
        ];
        for perm in all_permissions {
            for desktop_enabled in [false, true] {
                for server_online in [false, true] {
                    let s = DesktopNotificationState::new(
                        DesktopNotificationSettings {
                            enabled: desktop_enabled,
                            ..DesktopNotificationSettings::default()
                        },
                        perm,
                    );
                    assert_eq!(
                        s.nav_dot(&disabled_prefs, server_online),
                        DesktopNavDotState::Muted,
                        "expected Muted when Tier-1 disabled for ({perm:?}, desktop={desktop_enabled}, server={server_online})"
                    );
                }
            }
        }
    }

    #[test]
    fn decode_desktop_notification_click_target_resolves_notif_prefix_and_legacy_sessions() {
        assert_eq!(
            decode_desktop_notification_click_target("notif:rec-42"),
            Some(DesktopNotificationClickTarget::NotificationRecord {
                notification_id: "rec-42".to_string(),
            })
        );
        assert_eq!(
            decode_desktop_notification_click_target("  notif:  notif-123  "),
            Some(DesktopNotificationClickTarget::NotificationRecord {
                notification_id: "notif-123".to_string(),
            })
        );
        assert_eq!(
            decode_desktop_notification_click_target("notif:a:b"),
            Some(DesktopNotificationClickTarget::NotificationRecord {
                notification_id: "a:b".to_string(),
            })
        );
        assert_eq!(decode_desktop_notification_click_target("notif:"), None);
        assert_eq!(decode_desktop_notification_click_target("notif:   "), None);
        assert_eq!(decode_desktop_notification_click_target(""), None);
        assert_eq!(decode_desktop_notification_click_target("   "), None);
        assert_eq!(
            decode_desktop_notification_click_target("  sess-legacy-9 "),
            Some(DesktopNotificationClickTarget::LegacySession {
                session_id: "sess-legacy-9".to_string(),
            })
        );
        assert_eq!(
            decode_desktop_notification_click_target("notification-42"),
            Some(DesktopNotificationClickTarget::LegacySession {
                session_id: "notification-42".to_string(),
            })
        );
    }

    #[test]
    fn queued_done_suppression_handles_both_channel_orderings_and_never_swallows_error() {
        // Order A: acp_rx records before server_ui_rx consumes.
        let mut st = DesktopNotificationState::new(
            DesktopNotificationSettings::default(),
            DesktopNotificationPermission::Authorized,
        );
        st.record_queued_done_suppression("s-1");
        assert!(st.consume_queued_done_suppression("s-1", false));
        assert!(!st.consume_queued_done_suppression("s-1", false));
        assert!(st.suppressed_queued_done.is_empty());

        // Order B: server_ui_rx arrives before acp_rx TurnCompleted, sees queued follow-up,
        // records -1, then acp_rx record cancels -1 back to 0 so the next clean turn notifies.
        assert!(st.consume_queued_done_suppression("s-1", true));
        assert_eq!(st.suppressed_queued_done.get("s-1"), Some(&-1));
        st.record_queued_done_suppression("s-1");
        assert!(st.suppressed_queued_done.is_empty());
        assert!(!st.consume_queued_done_suppression("s-1", false));

        // Plan for an error event is never gated by queued-done suppression.
        let err_event = build_turn_notification_event("s-1", "Task", "repo", Some("failed"), None);
        let payload = plan_desktop_notification(&st.settings, &err_event, false).unwrap();
        assert_eq!(payload.identifier, "err-s-1");
    }

    #[test]
    fn prepare_test_notification_feedback_covers_all_permission_variants() {
        let cases = [
            (
                DesktopNotificationPermission::Authorized,
                true,
                Some("Test notification sent."),
                None,
            ),
            (
                DesktopNotificationPermission::Provisional,
                true,
                Some("Test notification sent."),
                None,
            ),
            (
                DesktopNotificationPermission::DevFallback,
                true,
                Some("Sent via macOS dev fallback (osascript)."),
                None,
            ),
            (
                DesktopNotificationPermission::NotDetermined,
                true,
                Some(
                    "Permission prompt requested — allow notifications to receive the test alert.",
                ),
                None,
            ),
            (DesktopNotificationPermission::Denied, true, None, None),
            (
                DesktopNotificationPermission::Unavailable,
                false,
                None,
                Some("Desktop notifications are unavailable on this platform."),
            ),
        ];

        for (perm, expected_deliver, expected_notice, expected_error) in cases {
            let mut st =
                DesktopNotificationState::new(DesktopNotificationSettings::default(), perm);
            st.last_notice = Some("stale notice".into());
            st.set_save_error("disk full");

            assert_eq!(
                st.prepare_test_notification_feedback(),
                expected_deliver,
                "deliver flag mismatch for {perm:?}"
            );
            assert_eq!(
                st.last_notice.as_deref(),
                expected_notice,
                "notice mismatch for {perm:?}"
            );
            assert_eq!(
                st.last_error.as_deref(),
                expected_error,
                "error mismatch for {perm:?}"
            );
        }

        // Denied preserves an unrelated delivery error while still clearing stale notice.
        let mut denied = DesktopNotificationState::new(
            DesktopNotificationSettings::default(),
            DesktopNotificationPermission::Denied,
        );
        denied.last_notice = Some("stale".into());
        denied.last_error = Some("Blocked by system".into());
        assert!(denied.prepare_test_notification_feedback());
        assert_eq!(denied.last_notice, None);
        assert_eq!(denied.last_error.as_deref(), Some("Blocked by system"));
    }

    #[test]
    fn clear_save_error_only_clears_settings_save_failures() {
        let mut st = DesktopNotificationState::new(
            DesktopNotificationSettings::default(),
            DesktopNotificationPermission::Authorized,
        );
        st.last_notice = Some("Saved earlier".into());
        st.set_save_error("sqlite busy");
        assert_eq!(st.last_notice, None);
        assert_eq!(
            st.last_error.as_deref(),
            Some("Failed to save notification settings: sqlite busy")
        );

        st.clear_save_error();
        assert_eq!(st.last_error, None);

        st.last_error = Some("osascript failed: denied".into());
        st.clear_save_error();
        assert_eq!(st.last_error.as_deref(), Some("osascript failed: denied"));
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

        st.last_notice = Some("Test notification sent.".into());
        assert_eq!(
            st.apply_action(&DesktopNotificationAction::PermissionUpdated(
                DesktopNotificationPermission::Denied,
            )),
            None
        );
        assert_eq!(st.permission, DesktopNotificationPermission::Denied);
        assert_eq!(st.last_notice, None);

        st.last_notice = Some("Test notification sent.".into());
        assert_eq!(
            st.apply_action(&DesktopNotificationAction::PermissionUpdated(
                DesktopNotificationPermission::Unavailable,
            )),
            None
        );
        assert_eq!(st.permission, DesktopNotificationPermission::Unavailable);
        assert_eq!(st.last_notice, None);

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

    #[test]
    fn unified_queued_done_reconciliation_covers_all_interleavings() {
        // 1. Server suppressed NotificationCreated; acp_rx recorded before AgentTurnNotify.
        let mut st = DesktopNotificationState::default();
        st.record_queued_done_suppression("s-1");
        st.reconcile_agent_turn_notify_suppression("s-1", false);
        assert!(st.suppressed_queued_done.is_empty());
        assert!(st.paired_turn_notify_consumed.is_empty());
        assert!(!st.consume_queued_done_suppression_for_notification("s-1", false));

        // 2. Server suppressed NotificationCreated; AgentTurnNotify arrived before acp_rx.
        let mut st = DesktopNotificationState::default();
        st.reconcile_agent_turn_notify_suppression("s-1", true);
        assert_eq!(st.suppressed_queued_done.get("s-1"), Some(&-1));
        st.record_queued_done_suppression("s-1");
        assert!(st.suppressed_queued_done.is_empty());
        assert!(st.paired_turn_notify_consumed.is_empty());
        assert!(!st.consume_queued_done_suppression_for_notification("s-1", false));

        // 3. Race: server emitted BOTH NotificationCreated and AgentTurnNotify; acp_rx first.
        let mut st = DesktopNotificationState::default();
        st.record_queued_done_suppression("s-1");
        assert!(st.consume_queued_done_suppression_for_notification("s-1", false));
        assert!(st.suppressed_queued_done.is_empty());
        assert_eq!(st.paired_turn_notify_consumed.get("s-1"), Some(&1));
        st.reconcile_agent_turn_notify_suppression("s-1", false);
        assert!(st.suppressed_queued_done.is_empty());
        assert!(st.paired_turn_notify_consumed.is_empty());
        // Next clean turn notifies normally.
        assert!(!st.consume_queued_done_suppression_for_notification("s-1", false));

        // 4. Race: server emitted BOTH NotificationCreated and AgentTurnNotify; server_ui_rx first.
        let mut st = DesktopNotificationState::default();
        assert!(st.consume_queued_done_suppression_for_notification("s-1", true));
        assert_eq!(st.suppressed_queued_done.get("s-1"), Some(&-1));
        assert_eq!(st.paired_turn_notify_consumed.get("s-1"), Some(&1));
        st.reconcile_agent_turn_notify_suppression("s-1", true);
        assert_eq!(st.suppressed_queued_done.get("s-1"), Some(&-1));
        assert!(st.paired_turn_notify_consumed.is_empty());
        st.record_queued_done_suppression("s-1");
        assert!(st.suppressed_queued_done.is_empty());
        assert!(!st.consume_queued_done_suppression_for_notification("s-1", false));

        // 5. Normal clean turn (no queue): banner fires, no leftover tokens.
        let mut st = DesktopNotificationState::default();
        assert!(!st.consume_queued_done_suppression_for_notification("s-1", false));
        assert!(st.paired_turn_notify_consumed.is_empty());
        st.reconcile_agent_turn_notify_suppression("s-1", false);
        assert!(st.suppressed_queued_done.is_empty());
        assert!(st.paired_turn_notify_consumed.is_empty());

        // 6. External LS poller clean completion (no AgentTurnNotify follows).
        let mut st = DesktopNotificationState::default();
        assert!(!st.consume_queued_done_suppression_for_notification("s-ext", false));
        assert!(st.suppressed_queued_done.is_empty());
        assert!(st.paired_turn_notify_consumed.is_empty());

        // Blank session ID is ignored safely.
        st.reconcile_agent_turn_notify_suppression("   ", true);
        assert!(!st.consume_queued_done_suppression_for_notification("   ", true));
        assert!(st.suppressed_queued_done.is_empty());
        assert!(st.paired_turn_notify_consumed.is_empty());
    }
}
