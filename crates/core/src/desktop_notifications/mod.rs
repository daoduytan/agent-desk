pub mod macos;
pub mod settings;

use std::sync::{Arc, mpsc};

pub use macos::default_desktop_notification_backend;
pub use settings::{DesktopNotificationSettings, DesktopNotificationSettingsPatch};

/// Maximum Unicode character length for notification body text (including ellipsis).
pub const MAX_BODY_CHARS: usize = 160;

/// Maximum Unicode character length for notification subtitle text (including ellipsis).
pub const MAX_SUBTITLE_CHARS: usize = 80;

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
}
