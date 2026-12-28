use std::sync::{Arc, Mutex, RwLock, mpsc};

use agent_desk_core::acp::PendingPermissionInfo;
use agent_desk_core::models::CoreError;
use agent_desk_core::notifications::{
    NewNotificationInput, NotificationKind, NotificationListFilter, NotificationPreferences,
    NotificationPreferencesPatch, NotificationRecord, NotificationSeverity, NotificationTarget,
    generate_notification_id,
};
use agent_desk_core::settings_store::SettingsStore;
use tokio::sync::{broadcast, mpsc as tokio_mpsc};

use crate::live::WsServerMessage;
use crate::push::PushPayload;
use crate::routes::{ServerUiEvent, emit_ui_event_to, read_unpoisoned, write_unpoisoned};

/// Unified server-side notification pipeline backed by `SettingsStore`,
/// cached Tier-1 [`NotificationPreferences`], WebSocket broadcasts, desktop
/// [`ServerUiEvent`] channels, and optional Web Push delivery.
#[derive(Debug)]
pub struct ServerNotificationHub {
    settings_store: Option<Arc<SettingsStore>>,
    preferences: RwLock<NotificationPreferences>,
    ws_tx: broadcast::Sender<WsServerMessage>,
    ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
    push_tx: Option<tokio_mpsc::UnboundedSender<PushPayload>>,
}

impl ServerNotificationHub {
    /// Creates a new hub, loading (and migrating on first run) persisted preferences
    /// from `settings_store` when available.
    pub fn new(
        settings_store: Option<Arc<SettingsStore>>,
        ws_tx: broadcast::Sender<WsServerMessage>,
        ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
        push_tx: Option<tokio_mpsc::UnboundedSender<PushPayload>>,
    ) -> Self {
        let initial_preferences = settings_store
            .as_deref()
            .map(|store| {
                store.load_notification_preferences().unwrap_or_else(|err| {
                    eprintln!(
                        "[agent-desk-server] warning: failed to load notification preferences: {err}"
                    );
                    NotificationPreferences::default()
                })
            })
            .unwrap_or_default();

        Self {
            settings_store,
            preferences: RwLock::new(initial_preferences),
            ws_tx,
            ui_event_tx,
            push_tx,
        }
    }

    /// Runs the single Tier-1 notification publish pipeline:
    /// checks `NotificationPreferences::allows_kind`, persists with dedupe + 200-cap pruning,
    /// broadcasts `WsServerMessage::NotificationCreated`, emits `ServerUiEvent::NotificationCreated`,
    /// and forwards a formatted `PushPayload` to `push_tx`.
    pub fn publish(&self, input: NewNotificationInput, now_ms: i64) -> Option<NotificationRecord> {
        let allowed = read_unpoisoned(&self.preferences).allows_kind(input.kind);
        if !allowed {
            return None;
        }

        let (record, unread_count) = if let Some(store) = self.settings_store.as_deref() {
            let record = match store.record_notification(input, now_ms) {
                Ok(Some(record)) => record,
                Ok(None) => return None,
                Err(err) => {
                    eprintln!("[agent-desk-server] warning: failed to persist notification: {err}");
                    return None;
                }
            };
            let unread_count = store.unread_notification_count().unwrap_or_else(|err| {
                eprintln!(
                    "[agent-desk-server] warning: failed to count unread notifications: {err}"
                );
                1
            });
            (record, unread_count)
        } else {
            let id_ts = input.created_at_ms.filter(|&ts| ts > 0).unwrap_or(now_ms);
            let record = input.into_record(generate_notification_id(id_ts), now_ms);
            (record, 0)
        };

        let _ = self.ws_tx.send(WsServerMessage::NotificationCreated {
            notification: record.clone(),
            unread_count,
        });
        emit_ui_event_to(
            &self.ui_event_tx,
            ServerUiEvent::NotificationCreated {
                notification: record.clone(),
                unread_count,
            },
        );
        if let Some(ref tx) = self.push_tx {
            let _ = tx.send(build_push_payload_for_notification(&record));
        }

        Some(record)
    }

    /// Publishes an `app_update` notification for `version`, normalized without a leading `v`/`V`
    /// and deduplicated permanently under `app-update:<version>`.
    pub fn publish_app_update_notification(
        &self,
        version: &str,
        notes: Option<&str>,
        now_ms: i64,
    ) -> Option<NotificationRecord> {
        let normalized = version.trim().trim_start_matches(['v', 'V']).trim();
        if normalized.is_empty() {
            return None;
        }
        let body = notes
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| NotificationKind::AppUpdate.default_body().to_string());

        let input = NewNotificationInput {
            kind: NotificationKind::AppUpdate,
            severity: Some(NotificationSeverity::Info),
            title: format!("Update available: v{normalized}"),
            subtitle: None,
            body,
            project_name: None,
            target: Some(NotificationTarget::AppUpdate {
                version: normalized.to_string(),
            }),
            dedupe_key: Some(format!("app-update:{normalized}")),
            created_at_ms: Some(now_ms),
        };
        self.publish(input, now_ms)
    }

    /// Lists stored notifications ordered newest-first matching `filter`.
    pub fn list(
        &self,
        filter: &NotificationListFilter,
    ) -> Result<Vec<NotificationRecord>, CoreError> {
        let Some(store) = self.settings_store.as_deref() else {
            return Ok(Vec::new());
        };
        store.list_notifications(filter)
    }

    /// Fetches a single notification record by ID, if present.
    pub fn get(&self, id: &str) -> Result<Option<NotificationRecord>, CoreError> {
        let Some(store) = self.settings_store.as_deref() else {
            return Ok(None);
        };
        store.get_notification(id)
    }

    /// Returns the number of unread notifications currently retained in `state.db`.
    pub fn unread_count(&self) -> Result<usize, CoreError> {
        let Some(store) = self.settings_store.as_deref() else {
            return Ok(0);
        };
        store.unread_notification_count()
    }

    /// Marks a single notification as read and broadcasts `NotificationsChanged` if modified.
    pub fn mark_read(&self, id: &str, now_ms: i64) -> Result<bool, CoreError> {
        let Some(store) = self.settings_store.as_deref() else {
            return Ok(false);
        };
        let changed = store.mark_notification_read(id, now_ms)?;
        if changed {
            let unread_count = store.unread_notification_count()?;
            self.emit_changed(unread_count);
        }
        Ok(changed)
    }

    /// Marks all unread notifications as read and broadcasts `NotificationsChanged` if any changed.
    pub fn mark_all_read(&self, now_ms: i64) -> Result<usize, CoreError> {
        let Some(store) = self.settings_store.as_deref() else {
            return Ok(0);
        };
        let updated = store.mark_all_notifications_read(now_ms)?;
        if updated > 0 {
            let unread_count = store.unread_notification_count()?;
            self.emit_changed(unread_count);
        }
        Ok(updated)
    }

    /// Deletes a notification by ID and broadcasts `NotificationsChanged` if removed
    /// (including already-read entries so open UI lists refresh).
    pub fn delete(&self, id: &str) -> Result<bool, CoreError> {
        let Some(store) = self.settings_store.as_deref() else {
            return Ok(false);
        };
        let deleted = store.delete_notification(id)?;
        if deleted {
            let unread_count = store.unread_notification_count()?;
            self.emit_changed(unread_count);
        }
        Ok(deleted)
    }

    /// Deletes all stored notifications and broadcasts `NotificationsChanged` if any were removed.
    pub fn clear(&self) -> Result<usize, CoreError> {
        let Some(store) = self.settings_store.as_deref() else {
            return Ok(0);
        };
        let removed = store.clear_notifications()?;
        if removed > 0 {
            let unread_count = store.unread_notification_count()?;
            self.emit_changed(unread_count);
        }
        Ok(removed)
    }

    /// Returns a snapshot of the cached Tier-1 [`NotificationPreferences`].
    pub fn preferences(&self) -> NotificationPreferences {
        read_unpoisoned(&self.preferences).clone()
    }

    /// Applies `patch` onto cached preferences, persists to `state.db` before updating cache
    /// (holding the preferences write lock across the DB write to preserve `preferences -> store.conn`
    /// ordering and prevent lost updates), and broadcasts `NotificationPreferencesUpdated`.
    pub fn update_preferences(
        &self,
        patch: &NotificationPreferencesPatch,
    ) -> Result<NotificationPreferences, CoreError> {
        if patch.is_empty() {
            return Ok(self.preferences());
        }

        let updated = {
            let mut guard = write_unpoisoned(&self.preferences);
            let next = guard.apply_patch(patch);
            if let Some(store) = self.settings_store.as_deref() {
                store.save_notification_preferences(&next)?;
            }
            *guard = next.clone();
            next
        };

        let _ = self
            .ws_tx
            .send(WsServerMessage::NotificationPreferencesUpdated {
                preferences: updated.clone(),
            });
        emit_ui_event_to(
            &self.ui_event_tx,
            ServerUiEvent::NotificationPreferencesUpdated {
                preferences: updated.clone(),
            },
        );
        Ok(updated)
    }

    fn emit_changed(&self, unread_count: usize) {
        let _ = self
            .ws_tx
            .send(WsServerMessage::NotificationsChanged { unread_count });
        emit_ui_event_to(
            &self.ui_event_tx,
            ServerUiEvent::NotificationsChanged { unread_count },
        );
    }
}

/// Formats a persisted [`NotificationRecord`] into a normalized Web Push [`PushPayload`].
pub fn build_push_payload_for_notification(record: &NotificationRecord) -> PushPayload {
    let raw_title = record.title.trim();
    let base_title = if raw_title.is_empty() {
        record.kind.default_title()
    } else {
        raw_title
    };
    let title = match record
        .project_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(project) if !base_title.to_lowercase().contains(&project.to_lowercase()) => {
            format!("{base_title} • {project}")
        }
        _ => base_title.to_string(),
    };

    let subtitle = record
        .subtitle
        .as_deref()
        .map(collapse_whitespace)
        .unwrap_or_default();
    let body_text = collapse_whitespace(&record.body);
    let body = match (subtitle.is_empty(), body_text.is_empty()) {
        (false, false) if body_text.to_lowercase() != subtitle.to_lowercase() => {
            format!("{subtitle} — {body_text}")
        }
        (false, _) => subtitle,
        (true, false) => body_text,
        (true, true) => record.kind.default_body().to_string(),
    };

    let tag = record
        .dedupe_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| record.id.clone());

    let kind = match record.kind {
        NotificationKind::SessionDone => "done",
        NotificationKind::SessionError => "error",
        NotificationKind::SessionPermission | NotificationKind::WorkflowCheckpoint => "warn",
        NotificationKind::GitNewPr => "git_pr",
        NotificationKind::AppUpdate => "app_update",
        NotificationKind::WorkflowStatus | NotificationKind::AutomationStatus => {
            match record.severity {
                NotificationSeverity::Success => "done",
                NotificationSeverity::Error => "error",
                NotificationSeverity::Warning => "warn",
                NotificationSeverity::Info => "info",
            }
        }
    }
    .to_string();

    let session_id = record
        .target
        .as_ref()
        .and_then(NotificationTarget::session_id)
        .unwrap_or("")
        .to_string();

    PushPayload {
        title,
        body,
        tag,
        url: record.pwa_hash_url(),
        kind,
        session_id,
    }
    .normalized()
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn trimmed_non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Builds a normalized [`NewNotificationInput`] for an ACP, Hook, or LS permission request.
pub(crate) fn build_permission_notification_input(
    info: &PendingPermissionInfo,
    project_name: Option<&str>,
    now_ms: i64,
) -> NewNotificationInput {
    let parent_id = info
        .parent_session_id
        .as_deref()
        .and_then(trimmed_non_empty);
    let title = if parent_id.is_some() {
        let sub_label = info
            .subagent_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Subagent");
        format!("Approval needed · {sub_label}")
    } else {
        NotificationKind::SessionPermission
            .default_title()
            .to_string()
    };

    let summary = info.summary.trim();
    let tool = info.tool_name.trim();
    let subtitle = (!tool.is_empty() && !summary.is_empty() && !tool.eq_ignore_ascii_case(summary))
        .then(|| tool.to_string());
    let body = if !summary.is_empty() {
        summary.to_string()
    } else if !tool.is_empty() {
        tool.to_string()
    } else {
        NotificationKind::SessionPermission
            .default_body()
            .to_string()
    };

    let target = if let Some(pid) = parent_id {
        Some(NotificationTarget::Session {
            session_id: pid,
            subagent_id: trimmed_non_empty(&info.session_id),
        })
    } else {
        trimmed_non_empty(&info.session_id).map(|sid| NotificationTarget::Session {
            session_id: sid,
            subagent_id: None,
        })
    };

    let dedupe_key = trimmed_non_empty(&info.id).map(|id| format!("perm:{id}"));

    NewNotificationInput {
        kind: NotificationKind::SessionPermission,
        severity: Some(NotificationSeverity::Warning),
        title,
        subtitle,
        body,
        project_name: project_name.and_then(trimmed_non_empty),
        target,
        dedupe_key,
        created_at_ms: Some(now_ms),
    }
}

/// Builds a normalized [`NewNotificationInput`] for session completion or error events.
pub(crate) fn build_session_notification_input(
    kind: NotificationKind,
    session_id: &str,
    project_name: Option<&str>,
    session_title: Option<&str>,
    detail: Option<&str>,
    now_ms: i64,
) -> NewNotificationInput {
    let subtitle = session_title.and_then(trimmed_non_empty);
    let detail_text = detail.map(str::trim).unwrap_or("");
    let body = if !detail_text.is_empty()
        && !subtitle
            .as_deref()
            .is_some_and(|s| detail_text.eq_ignore_ascii_case(s))
    {
        detail_text.to_string()
    } else if subtitle.is_some() {
        String::new()
    } else {
        kind.default_body().to_string()
    };

    let sid = session_id.trim();
    let target = (!sid.is_empty()).then(|| NotificationTarget::Session {
        session_id: sid.to_string(),
        subagent_id: None,
    });
    let dedupe_key = if !sid.is_empty() {
        match kind {
            NotificationKind::SessionDone => Some(format!("session-done:{sid}")),
            NotificationKind::SessionError => Some(format!("session-err:{sid}")),
            _ => None,
        }
    } else {
        None
    };

    NewNotificationInput {
        kind,
        severity: Some(kind.default_severity()),
        title: kind.default_title().to_string(),
        subtitle,
        body,
        project_name: project_name.and_then(trimmed_non_empty),
        target,
        dedupe_key,
        created_at_ms: Some(now_ms),
    }
}

/// Splits `"{prefix} — {detail}"` alert bodies into `(subtitle, body)` without duplicating prefix.
pub(crate) fn split_prefixed_body(prefix: &str, raw_body: &str) -> (Option<String>, String) {
    let clean_prefix = prefix.trim();
    let clean_body = raw_body.trim();
    if clean_prefix.is_empty() {
        return (None, clean_body.to_string());
    }
    let sep = format!("{clean_prefix} — ");
    if let Some(rest) = clean_body.strip_prefix(&sep) {
        return (Some(clean_prefix.to_string()), rest.trim().to_string());
    }
    if clean_body.is_empty() || clean_body.eq_ignore_ascii_case(clean_prefix) {
        return (Some(clean_prefix.to_string()), String::new());
    }
    (Some(clean_prefix.to_string()), clean_body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::desktop_notifications::settings::DesktopNotificationSettings;
    use agent_desk_core::notifications::{
        MAX_NOTIFICATION_RECORDS, RECURRING_NOTIFICATION_DEDUPE_TTL_MS,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDb {
        dir: PathBuf,
        store: Arc<SettingsStore>,
    }

    impl TempDb {
        fn new(label: &str) -> Self {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-srv-notif-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let store =
                Arc::new(SettingsStore::open(dir.join("state.db")).expect("open test state.db"));
            Self { dir, store }
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    struct HubHarness {
        _db: Option<TempDb>,
        hub: ServerNotificationHub,
        ws_rx: broadcast::Receiver<WsServerMessage>,
        ui_rx: mpsc::Receiver<ServerUiEvent>,
        push_rx: tokio_mpsc::UnboundedReceiver<PushPayload>,
    }

    impl HubHarness {
        fn with_store(label: &str) -> Self {
            let db = TempDb::new(label);
            let (ws_tx, ws_rx) = broadcast::channel(64);
            let (ui_tx, ui_rx) = mpsc::channel();
            let ui_event_tx = Arc::new(Mutex::new(vec![ui_tx]));
            let (push_tx, push_rx) = tokio_mpsc::unbounded_channel();
            let hub = ServerNotificationHub::new(
                Some(Arc::clone(&db.store)),
                ws_tx,
                ui_event_tx,
                Some(push_tx),
            );
            Self {
                _db: Some(db),
                hub,
                ws_rx,
                ui_rx,
                push_rx,
            }
        }

        fn without_store() -> Self {
            let (ws_tx, ws_rx) = broadcast::channel(64);
            let (ui_tx, ui_rx) = mpsc::channel();
            let ui_event_tx = Arc::new(Mutex::new(vec![ui_tx]));
            let (push_tx, push_rx) = tokio_mpsc::unbounded_channel();
            let hub = ServerNotificationHub::new(None, ws_tx, ui_event_tx, Some(push_tx));
            Self {
                _db: None,
                hub,
                ws_rx,
                ui_rx,
                push_rx,
            }
        }

        fn assert_no_events(&mut self) {
            assert!(
                self.ws_rx.try_recv().is_err(),
                "expected no WebSocket event"
            );
            assert!(self.ui_rx.try_recv().is_err(), "expected no UI event");
            assert!(
                self.push_rx.try_recv().is_err(),
                "expected no Web Push payload"
            );
        }
    }

    fn make_session_input(
        kind: NotificationKind,
        title: &str,
        dedupe_key: Option<&str>,
    ) -> NewNotificationInput {
        NewNotificationInput {
            kind,
            severity: None,
            title: title.to_string(),
            subtitle: Some("Main task".to_string()),
            body: "Done cleanly".to_string(),
            project_name: Some("agent-desk".to_string()),
            target: Some(NotificationTarget::Session {
                session_id: "sess-1".to_string(),
                subagent_id: None,
            }),
            dedupe_key: dedupe_key.map(ToString::to_string),
            created_at_ms: None,
        }
    }

    #[test]
    fn new_migrates_legacy_desktop_preferences_and_defaults_without_store() {
        let db = TempDb::new("migrate");
        db.store
            .save_desktop_notification_settings(&DesktopNotificationSettings {
                enabled: false,
                sound: false,
                notify_done: false,
                notify_error: true,
                notify_permission: false,
            })
            .unwrap();
        let (ws_tx, _) = broadcast::channel(8);
        let ui_tx = Arc::new(Mutex::new(Vec::new()));
        let hub = ServerNotificationHub::new(Some(Arc::clone(&db.store)), ws_tx, ui_tx, None);

        let prefs = hub.preferences();
        assert!(prefs.enabled);
        assert!(!prefs.session_done);
        assert!(prefs.session_error);
        assert!(!prefs.session_permission);
        assert!(prefs.git_new_pr);
        assert!(prefs.app_update);

        let bare = HubHarness::without_store();
        assert_eq!(bare.hub.preferences(), NotificationPreferences::default());
        assert_eq!(bare.hub.unread_count().unwrap(), 0);
        assert!(
            bare.hub
                .list(&NotificationListFilter::default())
                .unwrap()
                .is_empty()
        );
        assert_eq!(bare.hub.get("any").unwrap(), None);
        assert!(!bare.hub.mark_read("any", 100).unwrap());
        assert_eq!(bare.hub.mark_all_read(100).unwrap(), 0);
        assert!(!bare.hub.delete("any").unwrap());
        assert_eq!(bare.hub.clear().unwrap(), 0);
    }

    #[test]
    fn publish_persists_broadcasts_emits_ui_and_enqueues_push_when_allowed() {
        let mut h = HubHarness::with_store("publish-ok");
        let rec = h
            .hub
            .publish(
                make_session_input(
                    NotificationKind::SessionDone,
                    "Agent finished",
                    Some("done:1"),
                ),
                1_700_000_000_000,
            )
            .expect("notification should publish");

        assert_eq!(h.hub.unread_count().unwrap(), 1);
        assert_eq!(h.hub.get(&rec.id).unwrap(), Some(rec.clone()));

        assert_eq!(
            h.ws_rx.try_recv().unwrap(),
            WsServerMessage::NotificationCreated {
                notification: rec.clone(),
                unread_count: 1,
            }
        );
        assert_eq!(
            h.ui_rx.try_recv().unwrap(),
            ServerUiEvent::NotificationCreated {
                notification: rec,
                unread_count: 1,
            }
        );
        let push = h.push_rx.try_recv().unwrap();
        assert_eq!(push.title, "Agent finished • agent-desk");
        assert_eq!(push.body, "Main task — Done cleanly");
        assert_eq!(push.tag, "done:1");
        assert_eq!(push.url, "/#/session/sess-1");
        assert_eq!(push.kind, "done");
        assert_eq!(push.session_id, "sess-1");
        h.assert_no_events();
    }

    #[test]
    fn publish_formats_push_payload_for_all_kinds_and_severities() {
        let make_rec = |kind: NotificationKind,
                        severity: NotificationSeverity,
                        title: &str,
                        subtitle: Option<&str>,
                        body: &str,
                        project_name: Option<&str>,
                        target: Option<NotificationTarget>,
                        dedupe_key: Option<&str>| NotificationRecord {
            id: "notif-id".to_string(),
            category: kind.category(),
            kind,
            severity,
            title: title.to_string(),
            subtitle: subtitle.map(ToString::to_string),
            body: body.to_string(),
            project_name: project_name.map(ToString::to_string),
            target,
            dedupe_key: dedupe_key.map(ToString::to_string),
            created_at_ms: 1_000,
            read_at_ms: None,
        };

        let git_push = build_push_payload_for_notification(&make_rec(
            NotificationKind::GitNewPr,
            NotificationSeverity::Info,
            "PR #42 · org/repo",
            Some("alice"),
            "alice",
            Some("org/repo"),
            Some(NotificationTarget::PullRequest {
                repo_id: "r1".into(),
                number: 42,
            }),
            Some("git-pr:r1:42"),
        ));
        assert_eq!(git_push.title, "PR #42 · org/repo");
        assert_eq!(git_push.body, "alice");
        assert_eq!(git_push.tag, "git-pr:r1:42");
        assert_eq!(git_push.url, "/#/prs/r1/42");
        assert_eq!(git_push.kind, "git_pr");
        assert_eq!(git_push.session_id, "");

        let err_push = build_push_payload_for_notification(&make_rec(
            NotificationKind::SessionError,
            NotificationSeverity::Error,
            "",
            None,
            "",
            Some("myproj"),
            Some(NotificationTarget::Session {
                session_id: "s-err".into(),
                subagent_id: None,
            }),
            None,
        ));
        assert_eq!(err_push.title, "Agent error • myproj");
        assert_eq!(err_push.body, NotificationKind::SessionError.default_body());
        assert_eq!(err_push.tag, "notif-id");
        assert_eq!(err_push.kind, "error");
        assert_eq!(err_push.session_id, "s-err");

        let perm_push = build_push_payload_for_notification(&make_rec(
            NotificationKind::SessionPermission,
            NotificationSeverity::Warning,
            "Approve bash",
            None,
            "cargo test",
            None,
            Some(NotificationTarget::Session {
                session_id: "parent-1".into(),
                subagent_id: Some("sub-1".into()),
            }),
            Some("perm:p1"),
        ));
        assert_eq!(perm_push.kind, "warn");
        assert_eq!(perm_push.url, "/#/session/parent-1/subagent/sub-1");
        assert_eq!(perm_push.session_id, "parent-1");

        let cp_push = build_push_payload_for_notification(&make_rec(
            NotificationKind::WorkflowCheckpoint,
            NotificationSeverity::Warning,
            "Checkpoint",
            None,
            "Waiting",
            None,
            Some(NotificationTarget::WorkflowRun {
                run_id: "wfr-1".into(),
                feature_id: Some("feat-1".into()),
                session_id: Some("s-wf".into()),
            }),
            Some("wf-cp:wfr-1:s1"),
        ));
        assert_eq!(cp_push.kind, "warn");
        assert_eq!(cp_push.url, "/#/features?feature=feat-1");
        assert_eq!(cp_push.session_id, "s-wf");

        for (sev, expected_kind) in [
            (NotificationSeverity::Success, "done"),
            (NotificationSeverity::Error, "error"),
            (NotificationSeverity::Warning, "warn"),
            (NotificationSeverity::Info, "info"),
        ] {
            let wf = build_push_payload_for_notification(&make_rec(
                NotificationKind::WorkflowStatus,
                sev,
                "WF",
                None,
                "msg",
                None,
                None,
                None,
            ));
            assert_eq!(wf.kind, expected_kind);

            let auto = build_push_payload_for_notification(&make_rec(
                NotificationKind::AutomationStatus,
                sev,
                "Auto",
                None,
                "msg",
                None,
                Some(NotificationTarget::AutomationJob {
                    job_id: "j1".into(),
                    run_id: Some("r1".into()),
                    session_id: None,
                }),
                None,
            ));
            assert_eq!(auto.kind, expected_kind);
            assert_eq!(auto.url, "/#/workflows?tab=schedules&job=j1");
            assert_eq!(auto.session_id, "");
        }

        let update_push = build_push_payload_for_notification(&make_rec(
            NotificationKind::AppUpdate,
            NotificationSeverity::Info,
            "Update available: v0.8.0",
            None,
            "Bug fixes",
            None,
            Some(NotificationTarget::AppUpdate {
                version: "0.8.0".into(),
            }),
            Some("app-update:0.8.0"),
        ));
        assert_eq!(update_push.kind, "app_update");
        assert_eq!(update_push.url, "/#/settings?tab=updates&version=0.8.0");
    }

    #[test]
    fn publish_suppresses_all_outputs_when_master_or_kind_disabled() {
        let mut h = HubHarness::with_store("suppress");

        // Disable master switch.
        let prefs = h
            .hub
            .update_preferences(&NotificationPreferencesPatch {
                enabled: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert!(!prefs.enabled);
        assert!(matches!(
            h.ws_rx.try_recv(),
            Ok(WsServerMessage::NotificationPreferencesUpdated { .. })
        ));
        assert!(matches!(
            h.ui_rx.try_recv(),
            Ok(ServerUiEvent::NotificationPreferencesUpdated { .. })
        ));

        for kind in NotificationKind::ALL {
            assert_eq!(
                h.hub
                    .publish(make_session_input(kind, "Blocked", None), 1_000),
                None
            );
            h.assert_no_events();
        }
        assert_eq!(h.hub.unread_count().unwrap(), 0);
        assert!(
            h.hub
                .list(&NotificationListFilter::default())
                .unwrap()
                .is_empty()
        );

        // Re-enable master, disable only git_new_pr.
        h.hub
            .update_preferences(&NotificationPreferencesPatch {
                enabled: Some(true),
                git_new_pr: Some(false),
                ..Default::default()
            })
            .unwrap();
        let _ = h.ws_rx.try_recv();
        let _ = h.ui_rx.try_recv();

        assert_eq!(
            h.hub.publish(
                make_session_input(NotificationKind::GitNewPr, "Blocked PR", None),
                2_000
            ),
            None
        );
        h.assert_no_events();
        assert_eq!(h.hub.unread_count().unwrap(), 0);

        // Enabled kind still publishes normally.
        assert!(
            h.hub
                .publish(
                    make_session_input(NotificationKind::SessionDone, "Allowed done", None),
                    2_100
                )
                .is_some()
        );
        assert_eq!(h.hub.unread_count().unwrap(), 1);
        assert!(matches!(
            h.ws_rx.try_recv(),
            Ok(WsServerMessage::NotificationCreated {
                unread_count: 1,
                ..
            })
        ));
        assert!(matches!(
            h.ui_rx.try_recv(),
            Ok(ServerUiEvent::NotificationCreated {
                unread_count: 1,
                ..
            })
        ));
        assert!(h.push_rx.try_recv().is_ok());
    }

    #[test]
    fn publish_respects_exact_and_ttl_dedupe_and_200_cap() {
        let mut h = HubHarness::with_store("dedupe-cap");
        let base = 1_700_000_000_000_i64;

        // Exact dedupe keys suppress repeats without emitting WS/UI/Push.
        for (kind, key) in [
            (NotificationKind::AppUpdate, "app-update:0.7.0"),
            (NotificationKind::GitNewPr, "git-pr:repo:1"),
            (NotificationKind::SessionPermission, "perm:p-1"),
            (NotificationKind::WorkflowCheckpoint, "wf-cp:r1:s1"),
        ] {
            assert!(
                h.hub
                    .publish(make_session_input(kind, "first", Some(key)), base)
                    .is_some()
            );
            let _ = h.ws_rx.try_recv();
            let _ = h.ui_rx.try_recv();
            let _ = h.push_rx.try_recv();

            assert_eq!(
                h.hub.publish(
                    make_session_input(kind, "dup", Some(key)),
                    base + 86_400_000
                ),
                None
            );
            h.assert_no_events();
        }

        // TTL dedupe for recurring session_done.
        assert!(
            h.hub
                .publish(
                    make_session_input(
                        NotificationKind::SessionDone,
                        "d1",
                        Some("session-done:s1")
                    ),
                    base
                )
                .is_some()
        );
        let _ = h.ws_rx.try_recv();
        let _ = h.ui_rx.try_recv();
        let _ = h.push_rx.try_recv();

        assert_eq!(
            h.hub.publish(
                make_session_input(NotificationKind::SessionDone, "d2", Some("session-done:s1")),
                base + RECURRING_NOTIFICATION_DEDUPE_TTL_MS - 1
            ),
            None
        );
        h.assert_no_events();

        assert!(
            h.hub
                .publish(
                    make_session_input(
                        NotificationKind::SessionDone,
                        "d3",
                        Some("session-done:s1")
                    ),
                    base + RECURRING_NOTIFICATION_DEDUPE_TTL_MS
                )
                .is_some()
        );

        // 200-cap pruning keeps unread_count <= 200.
        for i in 0..205_i64 {
            assert!(
                h.hub
                    .publish(
                        make_session_input(NotificationKind::SessionDone, &format!("n-{i}"), None),
                        base + 20_000 + i
                    )
                    .is_some()
            );
        }
        assert_eq!(h.hub.unread_count().unwrap(), MAX_NOTIFICATION_RECORDS);
    }

    #[test]
    fn mutation_methods_emit_notifications_changed_only_when_state_changes() {
        let mut h = HubHarness::with_store("mutations");
        let n1 = h
            .hub
            .publish(
                make_session_input(NotificationKind::SessionDone, "one", None),
                1_000,
            )
            .unwrap();
        let n2 = h
            .hub
            .publish(
                make_session_input(NotificationKind::SessionError, "two", None),
                1_001,
            )
            .unwrap();
        let n3 = h
            .hub
            .publish(
                make_session_input(NotificationKind::GitNewPr, "three", None),
                1_002,
            )
            .unwrap();
        while h.ws_rx.try_recv().is_ok() {}
        while h.ui_rx.try_recv().is_ok() {}
        while h.push_rx.try_recv().is_ok() {}

        // Mark single unread as read.
        assert!(h.hub.mark_read(&n1.id, 2_000).unwrap());
        assert_eq!(
            h.ws_rx.try_recv().unwrap(),
            WsServerMessage::NotificationsChanged { unread_count: 2 }
        );
        assert_eq!(
            h.ui_rx.try_recv().unwrap(),
            ServerUiEvent::NotificationsChanged { unread_count: 2 }
        );
        // Repeating mark_read on already-read item is a silent no-op.
        assert!(!h.hub.mark_read(&n1.id, 2_001).unwrap());
        h.assert_no_events();

        // Deleting an already-read item still emits NotificationsChanged (unread stays 2).
        assert!(h.hub.delete(&n1.id).unwrap());
        assert_eq!(
            h.ws_rx.try_recv().unwrap(),
            WsServerMessage::NotificationsChanged { unread_count: 2 }
        );
        assert_eq!(
            h.ui_rx.try_recv().unwrap(),
            ServerUiEvent::NotificationsChanged { unread_count: 2 }
        );
        // Deleting missing ID is a silent no-op.
        assert!(!h.hub.delete("missing").unwrap());
        h.assert_no_events();

        // Deleting an unread item decrements unread_count.
        assert!(h.hub.delete(&n2.id).unwrap());
        assert_eq!(
            h.ws_rx.try_recv().unwrap(),
            WsServerMessage::NotificationsChanged { unread_count: 1 }
        );
        assert_eq!(
            h.ui_rx.try_recv().unwrap(),
            ServerUiEvent::NotificationsChanged { unread_count: 1 }
        );

        // mark_all_read marks remaining unread and second call is a silent no-op.
        assert_eq!(h.hub.mark_all_read(3_000).unwrap(), 1);
        assert_eq!(
            h.ws_rx.try_recv().unwrap(),
            WsServerMessage::NotificationsChanged { unread_count: 0 }
        );
        assert_eq!(
            h.ui_rx.try_recv().unwrap(),
            ServerUiEvent::NotificationsChanged { unread_count: 0 }
        );
        assert_eq!(h.hub.mark_all_read(3_001).unwrap(), 0);
        h.assert_no_events();
        assert!(h.hub.get(&n3.id).unwrap().unwrap().is_read());

        // clear removes remaining read row and emits NotificationsChanged(0); second call is no-op.
        assert_eq!(h.hub.clear().unwrap(), 1);
        assert_eq!(
            h.ws_rx.try_recv().unwrap(),
            WsServerMessage::NotificationsChanged { unread_count: 0 }
        );
        assert_eq!(
            h.ui_rx.try_recv().unwrap(),
            ServerUiEvent::NotificationsChanged { unread_count: 0 }
        );
        assert_eq!(h.hub.clear().unwrap(), 0);
        h.assert_no_events();
    }

    #[test]
    fn update_preferences_persists_across_reopen_and_empty_patch_is_noop() {
        let mut h = HubHarness::with_store("prefs-persist");
        let store = Arc::clone(&h._db.as_ref().unwrap().store);

        let unchanged = h
            .hub
            .update_preferences(&NotificationPreferencesPatch::default())
            .unwrap();
        assert_eq!(unchanged, NotificationPreferences::default());
        h.assert_no_events();

        let updated = h
            .hub
            .update_preferences(&NotificationPreferencesPatch {
                git_new_pr: Some(false),
                workflow_status: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert!(!updated.git_new_pr);
        assert!(!updated.workflow_status);
        assert_eq!(h.hub.preferences(), updated);
        assert_eq!(
            h.ws_rx.try_recv().unwrap(),
            WsServerMessage::NotificationPreferencesUpdated {
                preferences: updated.clone(),
            }
        );
        assert_eq!(
            h.ui_rx.try_recv().unwrap(),
            ServerUiEvent::NotificationPreferencesUpdated {
                preferences: updated.clone(),
            }
        );

        let (ws_tx2, _) = broadcast::channel(8);
        let reloaded =
            ServerNotificationHub::new(Some(store), ws_tx2, Arc::new(Mutex::new(Vec::new())), None);
        assert_eq!(reloaded.preferences(), updated);
    }

    #[test]
    fn publish_app_update_notification_normalizes_dedupes_and_respects_toggle() {
        let mut h = HubHarness::with_store("app-update");
        assert_eq!(
            h.hub.publish_app_update_notification("   ", None, 1_000),
            None
        );
        assert_eq!(
            h.hub.publish_app_update_notification("v  ", None, 1_000),
            None
        );
        h.assert_no_events();

        let rec = h
            .hub
            .publish_app_update_notification("v0.7.0", Some("New notification center"), 1_000)
            .expect("app update notification should publish");
        assert_eq!(rec.kind, NotificationKind::AppUpdate);
        assert_eq!(rec.title, "Update available: v0.7.0");
        assert_eq!(rec.body, "New notification center");
        assert_eq!(rec.dedupe_key.as_deref(), Some("app-update:0.7.0"));
        assert_eq!(
            rec.target,
            Some(NotificationTarget::AppUpdate {
                version: "0.7.0".to_string(),
            })
        );
        assert!(matches!(
            h.ws_rx.try_recv(),
            Ok(WsServerMessage::NotificationCreated {
                unread_count: 1,
                ..
            })
        ));
        assert!(matches!(
            h.ui_rx.try_recv(),
            Ok(ServerUiEvent::NotificationCreated {
                unread_count: 1,
                ..
            })
        ));
        let push = h.push_rx.try_recv().unwrap();
        assert_eq!(push.kind, "app_update");
        assert_eq!(push.url, "/#/settings?tab=updates&version=0.7.0");
        assert_eq!(push.tag, "app-update:0.7.0");

        // Normalized repeat without 'v' prefix is deduplicated permanently.
        assert_eq!(
            h.hub
                .publish_app_update_notification("0.7.0", Some("Repeat"), 9_000_000),
            None
        );
        h.assert_no_events();

        // Blank notes fall back to default body; disabled app_update suppresses publish.
        let rec2 = h
            .hub
            .publish_app_update_notification("V0.8.0", Some("  "), 2_000)
            .unwrap();
        assert_eq!(rec2.body, NotificationKind::AppUpdate.default_body());
        let _ = h.ws_rx.try_recv();
        let _ = h.ui_rx.try_recv();
        let _ = h.push_rx.try_recv();

        h.hub
            .update_preferences(&NotificationPreferencesPatch {
                app_update: Some(false),
                ..Default::default()
            })
            .unwrap();
        let _ = h.ws_rx.try_recv();
        let _ = h.ui_rx.try_recv();

        assert_eq!(
            h.hub
                .publish_app_update_notification("0.9.0", Some("Blocked"), 3_000),
            None
        );
        h.assert_no_events();
    }

    #[test]
    fn publish_without_store_still_emits_events_with_zero_unread_count() {
        let mut h = HubHarness::without_store();
        let rec = h
            .hub
            .publish(
                make_session_input(NotificationKind::SessionDone, "In-mem", Some("k1")),
                1_000,
            )
            .expect("should emit even without store");
        assert_eq!(
            h.ws_rx.try_recv().unwrap(),
            WsServerMessage::NotificationCreated {
                notification: rec.clone(),
                unread_count: 0,
            }
        );
        assert_eq!(
            h.ui_rx.try_recv().unwrap(),
            ServerUiEvent::NotificationCreated {
                notification: rec,
                unread_count: 0,
            }
        );
        assert!(h.push_rx.try_recv().is_ok());
    }

    #[test]
    fn build_permission_notification_input_and_push_deep_link_subagent_and_direct() {
        let direct = PendingPermissionInfo {
            id: "hook-perm-1".to_string(),
            session_id: "root-1".to_string(),
            tool_name: "run_command".to_string(),
            summary: "ls -la".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 100,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        };
        let direct_input = build_permission_notification_input(&direct, Some("agent-desk"), 100);
        assert_eq!(direct_input.kind, NotificationKind::SessionPermission);
        assert_eq!(direct_input.severity, Some(NotificationSeverity::Warning));
        assert_eq!(direct_input.title, "Approval needed");
        assert_eq!(direct_input.subtitle.as_deref(), Some("run_command"));
        assert_eq!(direct_input.body, "ls -la");
        assert_eq!(direct_input.project_name.as_deref(), Some("agent-desk"));
        assert_eq!(direct_input.dedupe_key.as_deref(), Some("perm:hook-perm-1"));
        assert_eq!(
            direct_input.target,
            Some(NotificationTarget::Session {
                session_id: "root-1".to_string(),
                subagent_id: None,
            })
        );
        let direct_rec = direct_input.into_record("n-1".to_string(), 100);
        let direct_push = build_push_payload_for_notification(&direct_rec);
        assert_eq!(direct_push.title, "Approval needed • agent-desk");
        assert_eq!(direct_push.body, "run_command — ls -la");
        assert_eq!(direct_push.tag, "perm:hook-perm-1");
        assert_eq!(direct_push.url, "/#/session/root-1");
        assert_eq!(direct_push.kind, "warn");
        assert_eq!(direct_push.session_id, "root-1");

        let sub = PendingPermissionInfo {
            id: "hook-perm-2".to_string(),
            session_id: "sub-1".to_string(),
            tool_name: "run_command".to_string(),
            summary: "run_command".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 200,
            questions: Vec::new(),
            parent_session_id: Some("root-1".to_string()),
            subagent_name: Some("Code Auditor".to_string()),
        };
        let sub_input = build_permission_notification_input(&sub, Some("ProjHook"), 200);
        assert_eq!(sub_input.title, "Approval needed · Code Auditor");
        assert_eq!(sub_input.subtitle, None);
        assert_eq!(sub_input.body, "run_command");
        assert_eq!(
            sub_input.target,
            Some(NotificationTarget::Session {
                session_id: "root-1".to_string(),
                subagent_id: Some("sub-1".to_string()),
            })
        );
        let sub_push =
            build_push_payload_for_notification(&sub_input.into_record("n-2".to_string(), 200));
        assert_eq!(sub_push.title, "Approval needed · Code Auditor • ProjHook");
        assert_eq!(sub_push.tag, "perm:hook-perm-2");
        assert_eq!(sub_push.url, "/#/session/root-1/subagent/sub-1");
        assert_eq!(sub_push.session_id, "root-1");
    }

    #[test]
    fn build_session_notification_input_and_push_format_done_and_error_copy() {
        let done = build_session_notification_input(
            NotificationKind::SessionDone,
            "s-42",
            Some("agent-desk"),
            Some("Fix PWA push"),
            Some("Added toast banner and transition poller."),
            500,
        );
        assert_eq!(done.kind, NotificationKind::SessionDone);
        assert_eq!(done.severity, Some(NotificationSeverity::Success));
        assert_eq!(done.title, "Agent completed");
        assert_eq!(done.subtitle.as_deref(), Some("Fix PWA push"));
        assert_eq!(done.body, "Added toast banner and transition poller.");
        assert_eq!(done.dedupe_key.as_deref(), Some("session-done:s-42"));
        let done_push =
            build_push_payload_for_notification(&done.into_record("n-done".to_string(), 500));
        assert_eq!(done_push.title, "Agent completed • agent-desk");
        assert_eq!(
            done_push.body,
            "Fix PWA push — Added toast banner and transition poller."
        );
        assert_eq!(done_push.tag, "session-done:s-42");
        assert_eq!(done_push.url, "/#/session/s-42");
        assert_eq!(done_push.kind, "done");
        assert_eq!(done_push.session_id, "s-42");

        let done_fallback = build_session_notification_input(
            NotificationKind::SessionDone,
            "s-empty",
            Some(" "),
            Some(""),
            None,
            600,
        );
        assert_eq!(done_fallback.project_name, None);
        assert_eq!(done_fallback.subtitle, None);
        assert_eq!(
            done_fallback.body,
            NotificationKind::SessionDone.default_body()
        );

        let err = build_session_notification_input(
            NotificationKind::SessionError,
            "s-err",
            Some("agent-desk"),
            Some("Run deploy"),
            Some("run deploy"),
            700,
        );
        assert_eq!(err.severity, Some(NotificationSeverity::Error));
        assert_eq!(err.dedupe_key.as_deref(), Some("session-err:s-err"));
        assert_eq!(err.body, "");
        let err_push =
            build_push_payload_for_notification(&err.into_record("n-err".to_string(), 700));
        assert_eq!(err_push.title, "Agent error • agent-desk");
        assert_eq!(err_push.body, "Run deploy");
        assert_eq!(err_push.tag, "session-err:s-err");
        assert_eq!(err_push.kind, "error");
        assert_eq!(err_push.session_id, "s-err");
    }

    #[test]
    fn split_prefixed_body_handles_separator_exact_match_and_blank_prefix() {
        assert_eq!(
            split_prefixed_body("Release", "Release — Step 2"),
            (Some("Release".to_string()), "Step 2".to_string())
        );
        assert_eq!(
            split_prefixed_body("Release", "release"),
            (Some("Release".to_string()), String::new())
        );
        assert_eq!(
            split_prefixed_body("Release", "Custom message"),
            (Some("Release".to_string()), "Custom message".to_string())
        );
        assert_eq!(
            split_prefixed_body("  ", "  Raw body  "),
            (None, "Raw body".to_string())
        );
    }
}
