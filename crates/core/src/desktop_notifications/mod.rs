pub mod macos;
pub mod settings;

use std::sync::{Arc, mpsc};

pub use macos::default_desktop_notification_backend;
pub use settings::{DesktopNotificationSettings, DesktopNotificationSettingsPatch};

use crate::notifications::NotificationRecord;

/// Maximum Unicode character length for notification title text (including ellipsis).
pub const MAX_TITLE_CHARS: usize = 80;

/// Maximum Unicode character length for notification body text (including ellipsis).
pub const MAX_BODY_CHARS: usize = 160;

/// Maximum Unicode character length for notification subtitle text (including ellipsis).
pub const MAX_SUBTITLE_CHARS: usize = 80;

/// Prefix encoded into the Objective-C `userInfo["session_id"]` click payload for notification records.
pub const NOTIFICATION_CLICK_TARGET_PREFIX: &str = "notif:";

/// Decoded destination carried in a desktop notification click callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopNotificationClickTarget {
    NotificationRecord { notification_id: String },
    LegacySession { session_id: String },
}

/// Encodes a notification record ID as `notif:<id>` for `ad_notif_deliver`, rejecting blank or NUL IDs.
pub fn encode_notification_click_target(notification_id: &str) -> Option<String> {
    let trimmed = notification_id.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    Some(format!("{NOTIFICATION_CLICK_TARGET_PREFIX}{trimmed}"))
}

/// Decodes a `notif:<id>` payload or falls back to a legacy raw `session_id`.
pub fn decode_notification_click_target(raw: &str) -> Option<DesktopNotificationClickTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix(NOTIFICATION_CLICK_TARGET_PREFIX) {
        let notif_id = rest.trim();
        if notif_id.is_empty() {
            None
        } else {
            Some(DesktopNotificationClickTarget::NotificationRecord {
                notification_id: notif_id.to_string(),
            })
        }
    } else {
        Some(DesktopNotificationClickTarget::LegacySession {
            session_id: trimmed.to_string(),
        })
    }
}

/// Coding-agent or test events that may produce a native desktop notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopNotificationEvent {
    AgentDone {
        session_id: String,
        session_title: String,
        project_name: String,
        summary: Option<String>,
    },
    AgentError {
        session_id: String,
        session_title: String,
        project_name: String,
        error: String,
    },
    PermissionRequested {
        session_id: String,
        perm_id: String,
        session_title: String,
        project_name: String,
        tool_name: String,
        command_preview: Option<String>,
    },
    Test {
        timestamp_ms: i64,
    },
}

/// Formatted payload ready for delivery to a desktop notification backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopNotificationPayload {
    pub identifier: String,
    pub title: String,
    pub subtitle: String,
    pub body: String,
    pub sound: bool,
    pub session_id: Option<String>,
}

impl DesktopNotificationPayload {
    /// Decodes the click target stored in `session_id`, if present and valid.
    pub fn click_target(&self) -> Option<DesktopNotificationClickTarget> {
        self.session_id
            .as_deref()
            .and_then(decode_notification_click_target)
    }
}

/// Effective macOS Notification Center authorization / delivery mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopNotificationPermission {
    NotDetermined,
    Authorized,
    Denied,
    Provisional,
    DevFallback,
    Unavailable,
}

/// Asynchronous events emitted back from the desktop notification backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopNotificationAction {
    PermissionUpdated(DesktopNotificationPermission),
    Clicked { session_id: String },
    DeliveryFailed { message: String },
}

impl DesktopNotificationAction {
    /// Decodes the click target carried by [`Self::Clicked`], if present and valid.
    pub fn click_target(&self) -> Option<DesktopNotificationClickTarget> {
        match self {
            Self::Clicked { session_id } => decode_notification_click_target(session_id),
            Self::PermissionUpdated(_) | Self::DeliveryFailed { .. } => None,
        }
    }
}

/// Callback sink installed on a [`DesktopNotificationBackend`].
pub type DesktopNotificationEventSink = Arc<dyn Fn(DesktopNotificationAction) + Send + Sync>;

/// Platform abstraction for native desktop notification delivery and permissions.
pub trait DesktopNotificationBackend: Send + Sync {
    fn permission_status(&self) -> DesktopNotificationPermission;
    fn is_bundled_app(&self) -> bool;
    fn set_event_sink(&self, sink: DesktopNotificationEventSink);
    fn refresh_permission(&self);
    fn request_permission(&self);
    fn deliver(&self, payload: DesktopNotificationPayload);
    fn open_system_settings(&self) -> Result<(), String>;
}

/// Facade wrapping a [`DesktopNotificationBackend`] and forwarding backend actions over an `mpsc` channel.
pub struct DesktopNotificationService {
    backend: Arc<dyn DesktopNotificationBackend>,
}

impl DesktopNotificationService {
    /// Creates a new service and connects the backend's event sink to the returned receiver.
    pub fn new(
        backend: Arc<dyn DesktopNotificationBackend>,
    ) -> (Self, mpsc::Receiver<DesktopNotificationAction>) {
        let (tx, rx) = mpsc::channel();
        backend.set_event_sink(Arc::new(move |action| {
            let _ = tx.send(action);
        }));
        (Self { backend }, rx)
    }

    pub fn permission_status(&self) -> DesktopNotificationPermission {
        self.backend.permission_status()
    }

    pub fn is_bundled_app(&self) -> bool {
        self.backend.is_bundled_app()
    }

    pub fn refresh_permission(&self) {
        self.backend.refresh_permission();
    }

    pub fn request_permission(&self) {
        self.backend.request_permission();
    }

    pub fn deliver(&self, payload: DesktopNotificationPayload) {
        self.backend.deliver(payload);
    }

    pub fn open_system_settings(&self) -> Result<(), String> {
        self.backend.open_system_settings()
    }
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", prefix.trim_end())
}

fn format_text(raw: &str, max_chars: usize) -> String {
    let collapsed = collapse_whitespace(raw);
    truncate_chars(&collapsed, max_chars)
}

fn format_subtitle(project_name: &str, session_title: &str) -> String {
    let project = collapse_whitespace(project_name);
    let title = collapse_whitespace(session_title);
    let joined = match (project.is_empty(), title.is_empty()) {
        (true, true) => String::new(),
        (false, true) => project,
        (true, false) => title,
        (false, false) if project == title => project,
        (false, false) => format!("{project} · {title}"),
    };
    truncate_chars(&joined, MAX_SUBTITLE_CHARS)
}

fn strip_nul(raw: &str) -> String {
    if raw.contains('\0') {
        raw.replace('\0', "")
    } else {
        raw.to_string()
    }
}

fn format_record_subtitle(project_name: Option<&str>, subtitle: Option<&str>) -> String {
    let project = project_name
        .map(|s| collapse_whitespace(&strip_nul(s)))
        .unwrap_or_default();
    let sub = subtitle
        .map(|s| collapse_whitespace(&strip_nul(s)))
        .unwrap_or_default();
    let joined = match (project.is_empty(), sub.is_empty()) {
        (true, true) => String::new(),
        (false, true) => project,
        (true, false) => sub,
        (false, false) if sub == project || sub.starts_with(&format!("{project} · ")) => sub,
        (false, false) => format!("{project} · {sub}"),
    };
    truncate_chars(&joined, MAX_SUBTITLE_CHARS)
}

/// Builds a macOS banner payload from a persisted [`NotificationRecord`].
///
/// Only checks Tier-2 channel gating (`settings.enabled` and `app_focused`); Tier-1 event
/// filtering is owned by [`crate::notifications::NotificationPreferences`].
pub fn plan_desktop_notification_from_record(
    settings: &DesktopNotificationSettings,
    record: &NotificationRecord,
    app_focused: bool,
) -> Option<DesktopNotificationPayload> {
    if !settings.enabled || app_focused {
        return None;
    }

    let raw_id = strip_nul(record.id.trim());
    let identifier = if raw_id.is_empty() {
        format!("notif-{}", record.kind.as_str())
    } else if raw_id.starts_with("notif-") {
        raw_id
    } else {
        format!("notif-{raw_id}")
    };

    let formatted_title = format_text(&strip_nul(&record.title), MAX_TITLE_CHARS);
    let title = if formatted_title.is_empty() {
        record.kind.default_title().to_string()
    } else {
        formatted_title
    };

    let subtitle =
        format_record_subtitle(record.project_name.as_deref(), record.subtitle.as_deref());

    let formatted_body = format_text(&strip_nul(&record.body), MAX_BODY_CHARS);
    let body = if formatted_body.is_empty() {
        record.kind.default_body().to_string()
    } else {
        formatted_body
    };

    Some(DesktopNotificationPayload {
        identifier,
        title,
        subtitle,
        body,
        sound: settings.sound,
        session_id: encode_notification_click_target(&record.id),
    })
}

/// Evaluates settings, window focus, and event type to build a notification payload, or `None` if suppressed.
pub fn plan_desktop_notification(
    settings: &DesktopNotificationSettings,
    event: &DesktopNotificationEvent,
    app_focused: bool,
) -> Option<DesktopNotificationPayload> {
    if let DesktopNotificationEvent::Test { timestamp_ms } = event {
        return Some(DesktopNotificationPayload {
            identifier: format!("test-{timestamp_ms}"),
            title: "Agent Desk".to_string(),
            subtitle: "Desktop notifications".to_string(),
            body: "Notifications are active on this Mac.".to_string(),
            sound: settings.sound,
            session_id: None,
        });
    }

    if !settings.enabled || app_focused {
        return None;
    }

    match event {
        DesktopNotificationEvent::AgentDone {
            session_id,
            session_title,
            project_name,
            summary,
        } => {
            if !settings.notify_done {
                return None;
            }
            let body = summary
                .as_deref()
                .map(|s| format_text(s, MAX_BODY_CHARS))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Session finished and is ready for review.".to_string());
            Some(DesktopNotificationPayload {
                identifier: format!("done-{session_id}"),
                title: "Agent completed".to_string(),
                subtitle: format_subtitle(project_name, session_title),
                body,
                sound: settings.sound,
                session_id: Some(session_id.clone()),
            })
        }
        DesktopNotificationEvent::AgentError {
            session_id,
            session_title,
            project_name,
            error,
        } => {
            if !settings.notify_error {
                return None;
            }
            let formatted_err = format_text(error, MAX_BODY_CHARS);
            let body = if formatted_err.is_empty() {
                "The agent stopped with an error.".to_string()
            } else {
                formatted_err
            };
            Some(DesktopNotificationPayload {
                identifier: format!("err-{session_id}"),
                title: "Agent error".to_string(),
                subtitle: format_subtitle(project_name, session_title),
                body,
                sound: settings.sound,
                session_id: Some(session_id.clone()),
            })
        }
        DesktopNotificationEvent::PermissionRequested {
            session_id,
            perm_id,
            session_title,
            project_name,
            tool_name,
            command_preview,
        } => {
            if !settings.notify_permission {
                return None;
            }
            let tool = collapse_whitespace(tool_name);
            let preview = command_preview
                .as_deref()
                .map(collapse_whitespace)
                .filter(|s| !s.is_empty());
            let raw_body = if tool.is_empty() {
                "Permission required to continue.".to_string()
            } else if let Some(p) = preview {
                format!("{tool}: {p}")
            } else {
                format!("{tool} requires approval.")
            };
            Some(DesktopNotificationPayload {
                identifier: format!("perm-{perm_id}"),
                title: "Approval needed".to_string(),
                subtitle: format_subtitle(project_name, session_title),
                body: truncate_chars(&raw_body, MAX_BODY_CHARS),
                sound: settings.sound,
                session_id: Some(session_id.clone()),
            })
        }
        DesktopNotificationEvent::Test { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_desktop_notification_filters_focus_master_and_per_event_flags() {
        let settings = DesktopNotificationSettings::default();
        let done = DesktopNotificationEvent::AgentDone {
            session_id: "s-1".into(),
            session_title: "Fix auth".into(),
            project_name: "agent-desk".into(),
            summary: Some("All tests pass.".into()),
        };
        assert!(plan_desktop_notification(&settings, &done, true).is_none());

        let p = plan_desktop_notification(&settings, &done, false).unwrap();
        assert_eq!(p.identifier, "done-s-1");
        assert_eq!(p.title, "Agent completed");
        assert_eq!(p.subtitle, "agent-desk · Fix auth");
        assert_eq!(p.body, "All tests pass.");
        assert!(p.sound);
        assert_eq!(p.session_id.as_deref(), Some("s-1"));

        let mut off = settings.clone();
        off.enabled = false;
        assert!(plan_desktop_notification(&off, &done, false).is_none());

        // Test event bypasses both `enabled == false` and `app_focused == true`.
        let test_p = plan_desktop_notification(
            &off,
            &DesktopNotificationEvent::Test { timestamp_ms: 42 },
            true,
        )
        .unwrap();
        assert_eq!(test_p.identifier, "test-42");
        assert_eq!(test_p.title, "Agent Desk");
        assert_eq!(test_p.subtitle, "Desktop notifications");
        assert_eq!(test_p.session_id, None);
        assert!(test_p.sound);
    }

    #[test]
    fn plan_desktop_notification_handles_error_permission_utf8_truncation_and_dedup() {
        let settings = DesktopNotificationSettings {
            sound: false,
            ..Default::default()
        };
        let long_vi = "Đã hoàn thành kiểm tra cấu hình thông báo máy tính ".repeat(6);
        let err = DesktopNotificationEvent::AgentError {
            session_id: "s-2".into(),
            session_title: "agent-desk".into(),
            project_name: "agent-desk".into(),
            error: format!("Line 1\n\t{long_vi}"),
        };
        let ep = plan_desktop_notification(&settings, &err, false).unwrap();
        assert_eq!(ep.identifier, "err-s-2");
        assert_eq!(ep.title, "Agent error");
        assert_eq!(ep.subtitle, "agent-desk"); // deduplicated equal project/title
        assert!(!ep.body.contains('\n'));
        assert!(ep.body.ends_with('…'));
        assert!(ep.body.chars().count() <= 160);
        assert!(!ep.sound);

        let perm = DesktopNotificationEvent::PermissionRequested {
            session_id: "s-root".into(),
            perm_id: "perm-99".into(),
            session_title: String::new(),
            project_name: "my-repo".into(),
            tool_name: "Bash".into(),
            command_preview: Some("cargo test --workspace".into()),
        };
        let pp = plan_desktop_notification(&settings, &perm, false).unwrap();
        assert_eq!(pp.identifier, "perm-perm-99");
        assert_eq!(pp.title, "Approval needed");
        assert_eq!(pp.subtitle, "my-repo");
        assert_eq!(pp.body, "Bash: cargo test --workspace");
        assert_eq!(pp.session_id.as_deref(), Some("s-root"));
    }

    #[test]
    fn plan_desktop_notification_respects_per_event_flags_and_fallback_copy() {
        let mut settings = DesktopNotificationSettings::default();
        let done_empty = DesktopNotificationEvent::AgentDone {
            session_id: "s-1".into(),
            session_title: "   ".into(),
            project_name: "   ".into(),
            summary: Some("  \n  ".into()),
        };
        let dp = plan_desktop_notification(&settings, &done_empty, false).unwrap();
        assert_eq!(dp.subtitle, "");
        assert_eq!(dp.body, "Session finished and is ready for review.");

        settings.notify_done = false;
        assert!(plan_desktop_notification(&settings, &done_empty, false).is_none());

        let err_empty = DesktopNotificationEvent::AgentError {
            session_id: "s-2".into(),
            session_title: "Chat".into(),
            project_name: "".into(),
            error: " \t ".into(),
        };
        let ep = plan_desktop_notification(&settings, &err_empty, false).unwrap();
        assert_eq!(ep.subtitle, "Chat");
        assert_eq!(ep.body, "The agent stopped with an error.");

        settings.notify_error = false;
        assert!(plan_desktop_notification(&settings, &err_empty, false).is_none());

        let perm_no_preview = DesktopNotificationEvent::PermissionRequested {
            session_id: "s-3".into(),
            perm_id: "p-1".into(),
            session_title: "T".into(),
            project_name: "P".into(),
            tool_name: "Edit".into(),
            command_preview: None,
        };
        let p1 = plan_desktop_notification(&settings, &perm_no_preview, false).unwrap();
        assert_eq!(p1.body, "Edit requires approval.");

        let perm_no_tool = DesktopNotificationEvent::PermissionRequested {
            session_id: "s-3".into(),
            perm_id: "p-2".into(),
            session_title: "T".into(),
            project_name: "P".into(),
            tool_name: "  ".into(),
            command_preview: Some("ignored".into()),
        };
        let p2 = plan_desktop_notification(&settings, &perm_no_tool, false).unwrap();
        assert_eq!(p2.body, "Permission required to continue.");

        settings.notify_permission = false;
        assert!(plan_desktop_notification(&settings, &perm_no_preview, false).is_none());
    }

    #[test]
    fn service_wires_backend_sink_and_forwards_calls() {
        use std::sync::Mutex;

        struct StubBackend {
            sink: Mutex<Option<DesktopNotificationEventSink>>,
            delivered: Mutex<Vec<DesktopNotificationPayload>>,
        }

        impl DesktopNotificationBackend for StubBackend {
            fn permission_status(&self) -> DesktopNotificationPermission {
                DesktopNotificationPermission::Authorized
            }
            fn is_bundled_app(&self) -> bool {
                true
            }
            fn set_event_sink(&self, sink: DesktopNotificationEventSink) {
                *self.sink.lock().unwrap() = Some(sink);
            }
            fn refresh_permission(&self) {
                if let Some(sink) = self.sink.lock().unwrap().as_ref() {
                    sink(DesktopNotificationAction::PermissionUpdated(
                        DesktopNotificationPermission::Authorized,
                    ));
                }
            }
            fn request_permission(&self) {}
            fn deliver(&self, payload: DesktopNotificationPayload) {
                self.delivered.lock().unwrap().push(payload);
            }
            fn open_system_settings(&self) -> Result<(), String> {
                Ok(())
            }
        }

        let backend = Arc::new(StubBackend {
            sink: Mutex::new(None),
            delivered: Mutex::new(Vec::new()),
        });
        let (service, rx) = DesktopNotificationService::new(backend.clone());
        assert_eq!(
            service.permission_status(),
            DesktopNotificationPermission::Authorized
        );
        assert!(service.is_bundled_app());
        assert!(service.open_system_settings().is_ok());
        service.refresh_permission();
        assert_eq!(
            rx.recv().unwrap(),
            DesktopNotificationAction::PermissionUpdated(DesktopNotificationPermission::Authorized)
        );

        let payload = plan_desktop_notification(
            &DesktopNotificationSettings::default(),
            &DesktopNotificationEvent::Test { timestamp_ms: 1 },
            false,
        )
        .unwrap();
        service.deliver(payload.clone());
        assert_eq!(backend.delivered.lock().unwrap().as_slice(), &[payload]);
    }

    #[test]
    fn click_target_encoding_and_decoding_supports_notif_prefix_and_legacy_sessions() {
        assert_eq!(
            encode_notification_click_target("  rec-42  "),
            Some("notif:rec-42".into())
        );
        assert_eq!(encode_notification_click_target("   "), None);
        assert_eq!(encode_notification_click_target("bad\0id"), None);

        assert_eq!(
            decode_notification_click_target("notif:rec-42"),
            Some(DesktopNotificationClickTarget::NotificationRecord {
                notification_id: "rec-42".into(),
            })
        );
        assert_eq!(
            decode_notification_click_target("  notif:  rec-99  "),
            Some(DesktopNotificationClickTarget::NotificationRecord {
                notification_id: "rec-99".into(),
            })
        );
        assert_eq!(decode_notification_click_target("notif:   "), None);
        assert_eq!(decode_notification_click_target("   "), None);
        assert_eq!(
            decode_notification_click_target("  sess-legacy-1 "),
            Some(DesktopNotificationClickTarget::LegacySession {
                session_id: "sess-legacy-1".into(),
            })
        );

        let clicked = DesktopNotificationAction::Clicked {
            session_id: "notif:abc".into(),
        };
        assert_eq!(
            clicked.click_target(),
            Some(DesktopNotificationClickTarget::NotificationRecord {
                notification_id: "abc".into(),
            })
        );
        assert_eq!(
            DesktopNotificationAction::PermissionUpdated(DesktopNotificationPermission::Authorized)
                .click_target(),
            None
        );
        assert_eq!(
            DesktopNotificationAction::DeliveryFailed {
                message: "err".into(),
            }
            .click_target(),
            None
        );
    }

    #[test]
    fn plan_desktop_notification_from_record_filters_tier2_only_and_formats_utf8_safely() {
        use crate::notifications::{
            NotificationCategory, NotificationKind, NotificationSeverity, NotificationTarget,
        };

        let make_record = |id: &str| NotificationRecord {
            id: id.into(),
            category: NotificationCategory::Session,
            kind: NotificationKind::SessionDone,
            severity: NotificationSeverity::Success,
            title: "Đã hoàn tất ".repeat(12),
            subtitle: Some("Fix login\nflow".into()),
            body: format!("Line 1\t{}", "Thông báo chi tiết 🚀 ".repeat(15)),
            project_name: Some("agent-desk".into()),
            target: Some(NotificationTarget::Session {
                session_id: "s-1".into(),
                subagent_id: None,
            }),
            dedupe_key: None,
            created_at_ms: 1_700_000_000_000,
            read_at_ms: None,
        };

        // Suppressed when app is focused or Tier-2 enabled is false.
        let rec = make_record("rec-1");
        let default_settings = DesktopNotificationSettings::default();
        assert!(plan_desktop_notification_from_record(&default_settings, &rec, true).is_none());

        let disabled = DesktopNotificationSettings {
            enabled: false,
            ..Default::default()
        };
        assert!(plan_desktop_notification_from_record(&disabled, &rec, false).is_none());

        // Legacy notify_done = false must NOT suppress record-based planning.
        let legacy_off = DesktopNotificationSettings {
            enabled: true,
            sound: false,
            notify_done: false,
            notify_error: false,
            notify_permission: false,
        };
        let payload = plan_desktop_notification_from_record(&legacy_off, &rec, false).unwrap();
        assert_eq!(payload.identifier, "notif-rec-1");
        assert!(!payload.sound);
        assert!(payload.title.ends_with('…'));
        assert!(payload.title.chars().count() <= MAX_TITLE_CHARS);
        assert_eq!(payload.subtitle, "agent-desk · Fix login flow");
        assert!(!payload.body.contains('\t'));
        assert!(payload.body.ends_with('…'));
        assert!(payload.body.chars().count() <= MAX_BODY_CHARS);
        assert_eq!(payload.session_id.as_deref(), Some("notif:rec-1"));
        assert_eq!(
            payload.click_target(),
            Some(DesktopNotificationClickTarget::NotificationRecord {
                notification_id: "rec-1".into(),
            })
        );

        // Identifier already prefixed with `notif-` is reused; `test-` IDs are prefixed safely.
        let already_prefixed = make_record("notif-xyz");
        let p_prefixed =
            plan_desktop_notification_from_record(&default_settings, &already_prefixed, false)
                .unwrap();
        assert_eq!(p_prefixed.identifier, "notif-xyz");
        assert!(p_prefixed.sound);
        assert_eq!(p_prefixed.session_id.as_deref(), Some("notif:notif-xyz"));

        let test_like = make_record("test-123");
        let p_test_like =
            plan_desktop_notification_from_record(&default_settings, &test_like, false).unwrap();
        assert_eq!(p_test_like.identifier, "notif-test-123");
        assert!(!p_test_like.identifier.starts_with("test-"));

        // Empty/NUL fields fall back cleanly and subtitles deduplicate.
        let fallback_rec = NotificationRecord {
            id: "bad\0id".into(),
            category: NotificationCategory::Update,
            kind: NotificationKind::AppUpdate,
            severity: NotificationSeverity::Info,
            title: " \0 ".into(),
            subtitle: Some("agent-desk · v0.7.0".into()),
            body: "\n\0\t".into(),
            project_name: Some("agent-desk".into()),
            target: None,
            dedupe_key: None,
            created_at_ms: 1_000,
            read_at_ms: None,
        };
        let p_fallback =
            plan_desktop_notification_from_record(&default_settings, &fallback_rec, false).unwrap();
        assert_eq!(p_fallback.identifier, "notif-badid");
        assert_eq!(p_fallback.title, "Update available");
        assert_eq!(p_fallback.subtitle, "agent-desk · v0.7.0");
        assert_eq!(p_fallback.body, "A new version of Agent Desk is available.");
        assert_eq!(p_fallback.session_id, None);
        assert_eq!(p_fallback.click_target(), None);

        let eq_sub = NotificationRecord {
            id: "  ".into(),
            subtitle: Some("agent-desk".into()),
            project_name: Some("agent-desk".into()),
            ..fallback_rec.clone()
        };
        let p_eq =
            plan_desktop_notification_from_record(&default_settings, &eq_sub, false).unwrap();
        assert_eq!(p_eq.identifier, "notif-app_update");
        assert_eq!(p_eq.subtitle, "agent-desk");
        assert_eq!(p_eq.session_id, None);

        let proj_only = NotificationRecord {
            subtitle: None,
            project_name: Some("repo".into()),
            ..eq_sub.clone()
        };
        assert_eq!(
            plan_desktop_notification_from_record(&default_settings, &proj_only, false)
                .unwrap()
                .subtitle,
            "repo"
        );

        let sub_only = NotificationRecord {
            subtitle: Some("PR #42".into()),
            project_name: None,
            ..eq_sub.clone()
        };
        assert_eq!(
            plan_desktop_notification_from_record(&default_settings, &sub_only, false)
                .unwrap()
                .subtitle,
            "PR #42"
        );

        let no_sub = NotificationRecord {
            subtitle: None,
            project_name: None,
            ..eq_sub
        };
        assert_eq!(
            plan_desktop_notification_from_record(&default_settings, &no_sub, false)
                .unwrap()
                .subtitle,
            ""
        );
    }
}
