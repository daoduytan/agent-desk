//! Pure helpers and GPUI rendering for the Desktop Top Bar Bell button,
//! Notification Center Popover, persistence/hub sync, and deep-link routing.

use agent_desk_core::acp::PendingPermissionInfo;
use agent_desk_core::models::CoreError;
use agent_desk_core::notifications::{
    MAX_NOTIFICATION_RECORDS, NewNotificationInput, NotificationKind, NotificationListFilter,
    NotificationRecord, NotificationSeverity, NotificationTarget, generate_notification_id,
};
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_server::{EmbeddedServerHandle, ServerRuntimeStatus};
use gpui::{
    Context, Div, ElementId, FontWeight, MouseButton, Rgba, Stateful, Window, div, prelude::*, px,
    rgba,
};

use crate::icons::{IconName, icon};
use crate::notification_center_state::{
    NotificationCategoryFilter, NotificationCenterState, NotificationReadFilter,
    format_unread_badge_count,
};
use crate::remote_access_state::SettingsTab;
use crate::remote_access_view::{NotificationPreferencesSink, hydrate_notification_preferences};
use crate::shell_layout::TITLEBAR_BAND_HEIGHT;
use crate::state::format_relative_time;
use crate::theme::{self, ThemeTokens};
use crate::ui_kit;
use crate::view::AgentDeskView;

/// Preferred width of the Notification Center popover card (px).
pub(crate) const NOTIFICATION_POPOVER_WIDTH_PX: f32 = 392.0;
/// Maximum height of the Notification Center popover card (px).
pub(crate) const NOTIFICATION_POPOVER_MAX_HEIGHT_PX: f32 = 560.0;
/// Minimum height of the Notification Center popover card on very short viewports (px).
pub(crate) const NOTIFICATION_POPOVER_MIN_HEIGHT_PX: f32 = 240.0;
/// Minimum edge margin kept around the popover inside the viewport (px).
pub(crate) const NOTIFICATION_POPOVER_EDGE_MARGIN_PX: f32 = 10.0;
/// Character limit for notification body previews inside the popover list.
pub(crate) const NOTIFICATION_PREVIEW_MAX_CHARS: usize = 140;

const POPOVER_TOP_GAP_PX: f32 = 6.0;
const POPOVER_BOTTOM_RESERVE_PX: f32 = 36.0;

fn token_alpha(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

fn trimmed_non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars_utf8(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", prefix.trim_end())
}

/// Server/store abstraction enabling unit tests without spawning the embedded HTTP server.
pub(crate) trait NotificationCenterSink {
    fn list_notifications(
        &self,
        filter: &NotificationListFilter,
    ) -> Result<Vec<NotificationRecord>, CoreError>;
    fn get_notification(&self, id: &str) -> Result<Option<NotificationRecord>, CoreError>;
    fn unread_notification_count(&self) -> Result<usize, CoreError>;
    fn mark_notification_read(&self, id: &str) -> Result<bool, CoreError>;
    fn mark_all_notifications_read(&self) -> Result<usize, CoreError>;
    fn delete_notification(&self, id: &str) -> Result<bool, CoreError>;
    fn clear_notifications(&self) -> Result<usize, CoreError>;
}

impl NotificationCenterSink for EmbeddedServerHandle {
    fn list_notifications(
        &self,
        filter: &NotificationListFilter,
    ) -> Result<Vec<NotificationRecord>, CoreError> {
        EmbeddedServerHandle::list_notifications(self, filter)
    }

    fn get_notification(&self, id: &str) -> Result<Option<NotificationRecord>, CoreError> {
        EmbeddedServerHandle::get_notification(self, id)
    }

    fn unread_notification_count(&self) -> Result<usize, CoreError> {
        EmbeddedServerHandle::unread_notification_count(self)
    }

    fn mark_notification_read(&self, id: &str) -> Result<bool, CoreError> {
        EmbeddedServerHandle::mark_notification_read(self, id)
    }

    fn mark_all_notifications_read(&self) -> Result<usize, CoreError> {
        EmbeddedServerHandle::mark_all_notifications_read(self)
    }

    fn delete_notification(&self, id: &str) -> Result<bool, CoreError> {
        EmbeddedServerHandle::delete_notification(self, id)
    }

    fn clear_notifications(&self) -> Result<usize, CoreError> {
        EmbeddedServerHandle::clear_notifications(self)
    }
}

fn default_list_filter() -> NotificationListFilter {
    NotificationListFilter {
        limit: Some(MAX_NOTIFICATION_RECORDS),
        ..NotificationListFilter::default()
    }
}

/// Hydrates stored notifications and unread count, preferring the live server hub
/// when online and falling back to `SettingsStore` when offline.
pub(crate) fn hydrate_notification_center_snapshot(
    state: &mut NotificationCenterState,
    server_sink: Option<&dyn NotificationCenterSink>,
    settings_store: Option<&SettingsStore>,
    fallback_unread: Option<usize>,
) {
    let filter = default_list_filter();
    if let Some(sink) = server_sink {
        match sink.list_notifications(&filter).and_then(|items| {
            sink.unread_notification_count()
                .map(|unread| (items, unread))
        }) {
            Ok((items, unread)) => state.apply_snapshot(items, unread),
            Err(err) => {
                state.set_error(format!("Failed to load notifications: {err}"));
                if let Some(unread) = fallback_unread {
                    state.unread_count = unread;
                }
            }
        }
        return;
    }

    if let Some(store) = settings_store {
        match store.list_notifications(&filter).and_then(|items| {
            store
                .unread_notification_count()
                .map(|unread| (items, unread))
        }) {
            Ok((items, unread)) => state.apply_snapshot(items, unread),
            Err(err) => {
                state.set_error(format!("Failed to load notifications: {err}"));
                if let Some(unread) = fallback_unread {
                    state.unread_count = unread;
                }
            }
        }
        return;
    }

    if let Some(unread) = fallback_unread {
        state.unread_count = unread;
    }
}

/// Resolves a notification record from in-memory state first, then server hub, then `SettingsStore`.
pub(crate) fn find_notification_record_with_fallback(
    state: &NotificationCenterState,
    id: &str,
    server_sink: Option<&dyn NotificationCenterSink>,
    settings_store: Option<&SettingsStore>,
) -> Option<NotificationRecord> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(record) = state.find_by_id(trimmed) {
        return Some(record.clone());
    }
    if let Some(sink) = server_sink
        && let Ok(Some(record)) = sink.get_notification(trimmed)
    {
        return Some(record);
    }
    if let Some(store) = settings_store
        && let Ok(Some(record)) = store.get_notification(trimmed)
    {
        return Some(record);
    }
    None
}

/// Marks a single notification read via server hub (online), `SettingsStore` (offline), or memory.
pub(crate) fn mark_notification_read_persisted(
    state: &mut NotificationCenterState,
    id: &str,
    now_ms: i64,
    server_sink: Option<&dyn NotificationCenterSink>,
    settings_store: Option<&SettingsStore>,
) {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(sink) = server_sink {
        match sink.mark_notification_read(trimmed) {
            Ok(_) => {
                let unread = sink.unread_notification_count().ok();
                state.apply_marked_read(trimmed, now_ms, unread);
            }
            Err(err) => state.set_error(format!("Failed to mark notification read: {err}")),
        }
        return;
    }
    if let Some(store) = settings_store {
        match store.mark_notification_read(trimmed, now_ms) {
            Ok(_) => {
                let unread = store.unread_notification_count().ok();
                state.apply_marked_read(trimmed, now_ms, unread);
            }
            Err(err) => state.set_error(format!("Failed to mark notification read: {err}")),
        }
        return;
    }
    state.apply_marked_read(trimmed, now_ms, None);
}

/// Marks all unread notifications read via server hub (online), `SettingsStore` (offline), or memory.
pub(crate) fn mark_all_notifications_read_persisted(
    state: &mut NotificationCenterState,
    now_ms: i64,
    server_sink: Option<&dyn NotificationCenterSink>,
    settings_store: Option<&SettingsStore>,
) {
    if let Some(sink) = server_sink {
        match sink.mark_all_notifications_read() {
            Ok(_) => state.apply_marked_all_read(now_ms),
            Err(err) => state.set_error(format!("Failed to mark all notifications read: {err}")),
        }
        return;
    }
    if let Some(store) = settings_store {
        match store.mark_all_notifications_read(now_ms) {
            Ok(_) => state.apply_marked_all_read(now_ms),
            Err(err) => state.set_error(format!("Failed to mark all notifications read: {err}")),
        }
        return;
    }
    state.apply_marked_all_read(now_ms);
}

/// Deletes a single notification via server hub (online), `SettingsStore` (offline), or memory.
pub(crate) fn delete_notification_persisted(
    state: &mut NotificationCenterState,
    id: &str,
    server_sink: Option<&dyn NotificationCenterSink>,
    settings_store: Option<&SettingsStore>,
) {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(sink) = server_sink {
        match sink.delete_notification(trimmed) {
            Ok(_) => {
                let unread = sink.unread_notification_count().ok();
                state.apply_deleted(trimmed, unread);
            }
            Err(err) => state.set_error(format!("Failed to delete notification: {err}")),
        }
        return;
    }
    if let Some(store) = settings_store {
        match store.delete_notification(trimmed) {
            Ok(_) => {
                let unread = store.unread_notification_count().ok();
                state.apply_deleted(trimmed, unread);
            }
            Err(err) => state.set_error(format!("Failed to delete notification: {err}")),
        }
        return;
    }
    state.apply_deleted(trimmed, None);
}

/// Clears all notifications via server hub (online), `SettingsStore` (offline), or memory.
pub(crate) fn clear_notifications_persisted(
    state: &mut NotificationCenterState,
    server_sink: Option<&dyn NotificationCenterSink>,
    settings_store: Option<&SettingsStore>,
) {
    if let Some(sink) = server_sink {
        match sink.clear_notifications() {
            Ok(_) => state.apply_cleared(),
            Err(err) => state.set_error(format!("Failed to clear notifications: {err}")),
        }
        return;
    }
    if let Some(store) = settings_store {
        match store.clear_notifications() {
            Ok(_) => state.apply_cleared(),
            Err(err) => state.set_error(format!("Failed to clear notifications: {err}")),
        }
        return;
    }
    state.apply_cleared();
}

/// Offline publish path honoring Tier-1 [`agent_desk_core::notifications::NotificationPreferences`],
/// dedupe rules, and 200-item pruning via `SettingsStore` (or in-memory when no store exists).
pub(crate) fn publish_notification_offline(
    state: &mut NotificationCenterState,
    input: NewNotificationInput,
    now_ms: i64,
    settings_store: Option<&SettingsStore>,
) -> Option<NotificationRecord> {
    if !state.preferences.allows_kind(input.kind) {
        return None;
    }
    if let Some(store) = settings_store {
        match store.record_notification(input, now_ms) {
            Ok(Some(record)) => {
                let unread = store.unread_notification_count().ok();
                state.apply_created(record.clone(), unread);
                state.clear_error();
                return Some(record);
            }
            Ok(None) => return None,
            Err(err) => {
                state.set_error(format!("Failed to save notification: {err}"));
                return None;
            }
        }
    }
    let id_ts = input.created_at_ms.filter(|&ts| ts > 0).unwrap_or(now_ms);
    let record = input.into_record(generate_notification_id(id_ts), now_ms);
    state.apply_created(record.clone(), None);
    Some(record)
}

/// Builds a normalized `session_done` or `session_error` input for offline publishing,
/// matching server hub copy and dedupe keys.
pub(crate) fn build_offline_turn_notification_input(
    session_id: &str,
    session_title: &str,
    project_name: &str,
    error: Option<&str>,
    summary: Option<&str>,
    now_ms: i64,
) -> NewNotificationInput {
    let kind = if error.is_some() {
        NotificationKind::SessionError
    } else {
        NotificationKind::SessionDone
    };
    let subtitle = trimmed_non_empty(session_title);
    let detail_raw = error.or(summary).map(str::trim).unwrap_or("");
    let body = if !detail_raw.is_empty()
        && !subtitle
            .as_deref()
            .is_some_and(|s| detail_raw.eq_ignore_ascii_case(s))
    {
        detail_raw.to_string()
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
    let dedupe_key = (!sid.is_empty()).then(|| match kind {
        NotificationKind::SessionDone => format!("session-done:{sid}"),
        NotificationKind::SessionError => format!("session-err:{sid}"),
        _ => format!("{}:{sid}", kind.as_str()),
    });

    NewNotificationInput {
        kind,
        severity: Some(kind.default_severity()),
        title: kind.default_title().to_string(),
        subtitle,
        body,
        project_name: trimmed_non_empty(project_name),
        target,
        dedupe_key,
        created_at_ms: Some(now_ms),
    }
}

/// Builds a normalized `session_permission` input for offline publishing,
/// routing subagent requests to their parent session with `subagent_id`.
pub(crate) fn build_offline_permission_notification_input(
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

/// Builds a normalized `app_update` notification input deduplicated permanently under `app-update:<version>`.
pub(crate) fn build_app_update_notification_input(
    version: &str,
    notes: Option<&str>,
    now_ms: i64,
) -> Option<NewNotificationInput> {
    let normalized = version.trim().trim_start_matches(['v', 'V']).trim();
    if normalized.is_empty() {
        return None;
    }
    let body = notes
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| NotificationKind::AppUpdate.default_body().to_string());
    Some(NewNotificationInput {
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
    })
}

/// Computes bounded `(width, max_height)` dimensions for the Notification Center popover.
pub(crate) fn compute_notification_popover_size(viewport_w: f32, viewport_h: f32) -> (f32, f32) {
    let safe_w = if viewport_w.is_finite() {
        viewport_w
    } else {
        NOTIFICATION_POPOVER_WIDTH_PX + NOTIFICATION_POPOVER_EDGE_MARGIN_PX * 2.0
    };
    let safe_h = if viewport_h.is_finite() {
        viewport_h
    } else {
        NOTIFICATION_POPOVER_MAX_HEIGHT_PX
            + TITLEBAR_BAND_HEIGHT
            + POPOVER_TOP_GAP_PX
            + POPOVER_BOTTOM_RESERVE_PX
    };
    let max_w = (safe_w - NOTIFICATION_POPOVER_EDGE_MARGIN_PX * 2.0).max(240.0);
    let width = NOTIFICATION_POPOVER_WIDTH_PX.min(max_w);
    let available_h =
        safe_h - TITLEBAR_BAND_HEIGHT - POPOVER_TOP_GAP_PX - POPOVER_BOTTOM_RESERVE_PX;
    let max_height = available_h
        .min(NOTIFICATION_POPOVER_MAX_HEIGHT_PX)
        .max(NOTIFICATION_POPOVER_MIN_HEIGHT_PX.min(available_h.max(120.0)));
    (width, max_height)
}

/// Formats the tooltip string for the top-bar notification bell button.
pub(crate) fn notification_bell_tooltip(unread_count: usize, master_enabled: bool) -> String {
    if !master_enabled {
        return "Notifications (muted)".to_string();
    }
    match unread_count {
        0 => "Notifications".to_string(),
        1 => "Notifications (1 unread)".to_string(),
        n => format!("Notifications ({n} unread)"),
    }
}

/// Selects the leading icon for a notification row based on kind and severity.
pub(crate) fn notification_item_icon(
    kind: NotificationKind,
    severity: NotificationSeverity,
) -> IconName {
    match kind {
        NotificationKind::SessionDone => match severity {
            NotificationSeverity::Error => IconName::XCircle,
            NotificationSeverity::Warning => IconName::AlertTriangle,
            _ => IconName::CheckCircle,
        },
        NotificationKind::SessionError => IconName::XCircle,
        NotificationKind::SessionPermission => IconName::ShieldCheck,
        NotificationKind::GitNewPr => IconName::GitPullRequest,
        NotificationKind::WorkflowCheckpoint => IconName::AlertTriangle,
        NotificationKind::WorkflowStatus => match severity {
            NotificationSeverity::Error => IconName::XCircle,
            NotificationSeverity::Success => IconName::CheckCircle,
            NotificationSeverity::Warning => IconName::AlertTriangle,
            NotificationSeverity::Info => IconName::Workflow,
        },
        NotificationKind::AutomationStatus => match severity {
            NotificationSeverity::Error => IconName::XCircle,
            NotificationSeverity::Success => IconName::CheckCircle,
            NotificationSeverity::Warning => IconName::AlertTriangle,
            NotificationSeverity::Info => IconName::Clock,
        },
        NotificationKind::AppUpdate => IconName::Download,
    }
}

/// Theme-token color set for a notification severity badge/accent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct NotificationSeverityColors {
    pub accent: Rgba,
    pub surface: Rgba,
    pub border: Rgba,
    pub ink: Rgba,
}

/// Resolves theme-aware severity colors from [`ThemeTokens`].
pub(crate) fn notification_severity_colors(
    severity: NotificationSeverity,
    p: &ThemeTokens,
) -> NotificationSeverityColors {
    match severity {
        NotificationSeverity::Success => NotificationSeverityColors {
            accent: p.status_positive,
            surface: p.status_positive_surface,
            border: p.status_positive_border,
            ink: p.status_positive_ink,
        },
        NotificationSeverity::Warning => NotificationSeverityColors {
            accent: p.accent_amber,
            surface: p.accent_amber_surface,
            border: p.accent_amber_border,
            ink: p.accent_amber_ink,
        },
        NotificationSeverity::Error => NotificationSeverityColors {
            accent: p.status_negative,
            surface: p.status_negative_surface,
            border: p.status_negative_border,
            ink: p.status_negative_ink,
        },
        NotificationSeverity::Info => NotificationSeverityColors {
            accent: p.accent_primary,
            surface: token_alpha(p.accent_primary, 0.14),
            border: token_alpha(p.accent_primary, 0.36),
            ink: p.accent_primary,
        },
    }
}

/// Returns a display-safe title falling back to the event kind default.
pub(crate) fn format_notification_title(record: &NotificationRecord) -> String {
    let collapsed = collapse_whitespace(&record.title);
    if collapsed.is_empty() {
        record.kind.default_title().to_string()
    } else {
        collapsed
    }
}

/// Combines `project_name` and `subtitle` without repeating an identical prefix.
pub(crate) fn format_notification_subtitle(record: &NotificationRecord) -> Option<String> {
    let project = record
        .project_name
        .as_deref()
        .map(collapse_whitespace)
        .filter(|s| !s.is_empty());
    let sub = record
        .subtitle
        .as_deref()
        .map(collapse_whitespace)
        .filter(|s| !s.is_empty());
    match (project, sub) {
        (None, None) => None,
        (Some(p), None) => Some(p),
        (None, Some(s)) => Some(s),
        (Some(p), Some(s)) if s == p || s.starts_with(&format!("{p} · ")) => Some(s),
        (Some(p), Some(s)) => Some(format!("{p} · {s}")),
    }
}

/// Collapses whitespace and truncates a notification body preview safely on UTF-8 boundaries.
pub(crate) fn truncate_notification_body(raw: &str, max_chars: usize) -> Option<String> {
    let collapsed = collapse_whitespace(raw);
    if collapsed.is_empty() || max_chars == 0 {
        return None;
    }
    Some(truncate_chars_utf8(&collapsed, max_chars))
}

/// Empty-state variant rendered inside the popover list body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotificationEmptyState {
    MasterMutedEmpty,
    NoNotifications,
    AllCaughtUp,
    NoMatchingFilter,
}

/// Determines which empty state (if any) the popover should render for current state/filters.
pub(crate) fn resolve_notification_empty_state(
    state: &NotificationCenterState,
) -> Option<NotificationEmptyState> {
    if !state.filtered_items().is_empty() {
        return None;
    }
    if state.items.is_empty() {
        if !state.preferences.enabled {
            Some(NotificationEmptyState::MasterMutedEmpty)
        } else {
            Some(NotificationEmptyState::NoNotifications)
        }
    } else if state.read_filter == NotificationReadFilter::Unread
        && state.category_filter == NotificationCategoryFilter::All
    {
        Some(NotificationEmptyState::AllCaughtUp)
    } else {
        Some(NotificationEmptyState::NoMatchingFilter)
    }
}

/// Resolved desktop deep-link destination for a notification target or record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DesktopNotificationRoute {
    Session {
        session_id: String,
        subagent_id: Option<String>,
    },
    PullRequest {
        repo_id: Option<String>,
        number: Option<i64>,
    },
    Feature {
        feature_id: String,
    },
    WorkflowRuns {
        run_id: Option<String>,
    },
    AutomationSchedules,
    SettingsGeneral,
    Chat,
}

/// Maps a typed [`NotificationTarget`] to its exact desktop navigation route.
pub(crate) fn resolve_notification_target_route(
    target: &NotificationTarget,
) -> DesktopNotificationRoute {
    match target {
        NotificationTarget::Session {
            session_id,
            subagent_id,
        } => {
            if let Some(sid) = trimmed_non_empty(session_id) {
                DesktopNotificationRoute::Session {
                    session_id: sid,
                    subagent_id: subagent_id.as_deref().and_then(trimmed_non_empty),
                }
            } else {
                DesktopNotificationRoute::Chat
            }
        }
        NotificationTarget::PullRequest { repo_id, number } => {
            let repo = trimmed_non_empty(repo_id);
            let num = (*number > 0).then_some(*number);
            match (repo, num) {
                (Some(r), Some(n)) => DesktopNotificationRoute::PullRequest {
                    repo_id: Some(r),
                    number: Some(n),
                },
                _ => DesktopNotificationRoute::PullRequest {
                    repo_id: None,
                    number: None,
                },
            }
        }
        NotificationTarget::WorkflowRun {
            run_id, feature_id, ..
        } => {
            if let Some(fid) = feature_id.as_deref().and_then(trimmed_non_empty) {
                DesktopNotificationRoute::Feature { feature_id: fid }
            } else {
                DesktopNotificationRoute::WorkflowRuns {
                    run_id: trimmed_non_empty(run_id),
                }
            }
        }
        NotificationTarget::AutomationJob { .. } => DesktopNotificationRoute::AutomationSchedules,
        NotificationTarget::AppUpdate { .. } => DesktopNotificationRoute::SettingsGeneral,
    }
}

/// Resolves a desktop navigation route from a full [`NotificationRecord`],
/// falling back by kind when `target` is absent.
pub(crate) fn resolve_notification_record_route(
    record: &NotificationRecord,
) -> DesktopNotificationRoute {
    if let Some(ref target) = record.target {
        return resolve_notification_target_route(target);
    }
    match record.kind {
        NotificationKind::GitNewPr => DesktopNotificationRoute::PullRequest {
            repo_id: None,
            number: None,
        },
        NotificationKind::WorkflowCheckpoint | NotificationKind::WorkflowStatus => {
            DesktopNotificationRoute::WorkflowRuns { run_id: None }
        }
        NotificationKind::AutomationStatus => DesktopNotificationRoute::AutomationSchedules,
        NotificationKind::AppUpdate => DesktopNotificationRoute::SettingsGeneral,
        NotificationKind::SessionDone
        | NotificationKind::SessionError
        | NotificationKind::SessionPermission => DesktopNotificationRoute::Chat,
    }
}

impl AgentDeskView {
    pub(crate) fn hydrate_notification_center_items(&mut self, fallback_unread: Option<usize>) {
        let server_sink: Option<&dyn NotificationCenterSink> =
            if matches!(self.server_status, ServerRuntimeStatus::Running { .. }) {
                self.server_handle
                    .as_deref()
                    .map(|h| h as &dyn NotificationCenterSink)
            } else {
                None
            };
        let store = self.settings_store.as_deref();
        hydrate_notification_center_snapshot(
            &mut self.state.notification_center,
            server_sink,
            store,
            fallback_unread,
        );
    }

    pub(crate) fn close_notification_center(&mut self, cx: &mut Context<Self>) {
        if self.state.notification_center.open {
            self.state.notification_center.close();
            cx.notify();
        }
    }

    pub(crate) fn toggle_notification_center_popover(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.notification_center.open {
            self.state.notification_center.close();
            cx.notify();
            return;
        }
        // Dismiss competing floating overlays before opening the Notification Center.
        self.sidebar_popover = None;
        self.inbox_filter_open = false;
        self.inbox_view_switcher_open = false;
        self.session_context_menu = None;
        self.session_lifecycle_popover = None;
        self.state.active_header_popover = crate::state::ActiveHeaderPopover::None;
        self.chat_selection = None;
        self.state.close_composer_pickers();
        let pref_sink: Option<&dyn NotificationPreferencesSink> =
            if matches!(self.server_status, ServerRuntimeStatus::Running { .. }) {
                self.server_handle
                    .as_deref()
                    .map(|h| h as &dyn NotificationPreferencesSink)
            } else {
                None
            };
        hydrate_notification_preferences(
            &mut self.state.notification_center,
            pref_sink,
            self.settings_store.as_deref(),
        );
        self.hydrate_notification_center_items(None);
        self.state.notification_center.open = true;
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn handle_mark_notification_read(&mut self, id: &str, cx: &mut Context<Self>) {
        let server_sink: Option<&dyn NotificationCenterSink> =
            if matches!(self.server_status, ServerRuntimeStatus::Running { .. }) {
                self.server_handle
                    .as_deref()
                    .map(|h| h as &dyn NotificationCenterSink)
            } else {
                None
            };
        let store = self.settings_store.as_deref();
        mark_notification_read_persisted(
            &mut self.state.notification_center,
            id,
            crate::view::now_epoch_ms(),
            server_sink,
            store,
        );
        cx.notify();
    }

    pub(crate) fn handle_mark_all_notifications_read(&mut self, cx: &mut Context<Self>) {
        let server_sink: Option<&dyn NotificationCenterSink> =
            if matches!(self.server_status, ServerRuntimeStatus::Running { .. }) {
                self.server_handle
                    .as_deref()
                    .map(|h| h as &dyn NotificationCenterSink)
            } else {
                None
            };
        let store = self.settings_store.as_deref();
        mark_all_notifications_read_persisted(
            &mut self.state.notification_center,
            crate::view::now_epoch_ms(),
            server_sink,
            store,
        );
        cx.notify();
    }

    pub(crate) fn handle_delete_notification(&mut self, id: &str, cx: &mut Context<Self>) {
        let server_sink: Option<&dyn NotificationCenterSink> =
            if matches!(self.server_status, ServerRuntimeStatus::Running { .. }) {
                self.server_handle
                    .as_deref()
                    .map(|h| h as &dyn NotificationCenterSink)
            } else {
                None
            };
        let store = self.settings_store.as_deref();
        delete_notification_persisted(&mut self.state.notification_center, id, server_sink, store);
        cx.notify();
    }

    pub(crate) fn handle_clear_all_notifications(&mut self, cx: &mut Context<Self>) {
        let server_sink: Option<&dyn NotificationCenterSink> =
            if matches!(self.server_status, ServerRuntimeStatus::Running { .. }) {
                self.server_handle
                    .as_deref()
                    .map(|h| h as &dyn NotificationCenterSink)
            } else {
                None
            };
        let store = self.settings_store.as_deref();
        clear_notifications_persisted(&mut self.state.notification_center, server_sink, store);
        cx.notify();
    }

    pub(crate) fn handle_click_notification_item(
        &mut self,
        record: NotificationRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if record.is_unread() {
            self.handle_mark_notification_read(&record.id, cx);
        }
        self.state.notification_center.close();
        self.navigate_to_notification_record(&record, window, cx);
    }

    /// Top-bar bell button with unread count badge (`1..=99`, `99+`, hidden at `0`).
    pub(crate) fn render_top_bar_notification_button(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_open = self.state.notification_center.open;
        let master_enabled = self.state.notification_center.preferences.enabled;
        let unread_count = self.state.notification_center.unread_count;
        let badge = format_unread_badge_count(unread_count);
        let tip = notification_bell_tooltip(unread_count, master_enabled);

        let mut btn = ui_kit::icon_button(
            "top-bar-notifications-btn",
            IconName::Bell,
            px(26.0),
            px(15.0),
            is_open,
            p,
        )
        .relative();

        if let Some(label) = badge {
            btn = btn.child(
                div()
                    .absolute()
                    .top(px(-2.0))
                    .right(px(-3.0))
                    .min_w(px(15.0))
                    .h(px(14.0))
                    .px(px(3.5))
                    .rounded_full()
                    .bg(p.status_negative)
                    .border_1()
                    .border_color(p.bg_deep)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(9.5))
                    .font_weight(FontWeight::BOLD)
                    .line_height(px(10.0))
                    .text_color(p.option_check_ink)
                    .child(label),
            );
        } else if !master_enabled {
            btn = btn.opacity(0.6);
        }

        div()
            .relative()
            .flex_shrink_0()
            .child(ui_kit::with_tooltip(btn, tip, p).on_click(cx.listener(
                |this, _event, window, cx| {
                    this.toggle_notification_center_popover(window, cx);
                },
            )))
    }

    /// Root-level floating Notification Center popover anchored beneath the top-right bell button.
    pub(crate) fn render_notification_center_popover(
        &self,
        now_ms: i64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let viewport = window.viewport_size();
        let (popover_w, popover_max_h) = compute_notification_popover_size(
            f32::from(viewport.width),
            f32::from(viewport.height),
        );
        let nc = &self.state.notification_center;
        let has_items = !nc.items.is_empty();
        let has_unread = nc.unread_count > 0;
        let unread_badge = nc.format_unread_badge();
        let master_muted = !nc.preferences.enabled;
        let active_read = nc.read_filter;
        let active_category = nc.category_filter;
        let visible_items: Vec<NotificationRecord> =
            nc.filtered_items().into_iter().cloned().collect();
        let empty_state = resolve_notification_empty_state(nc);
        let last_error = nc.last_error.clone();

        // Header row: title + unread badge + Mark all read + Clear all + Settings shortcut
        let mut header_left = div().flex().items_center().gap(px(7.0)).min_w_0().child(
            div()
                .text_size(px(13.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_primary)
                .child("Notifications"),
        );
        if let Some(badge) = unread_badge {
            header_left = header_left.child(
                div()
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded_full()
                    .bg(token_alpha(p.accent_primary, 0.16))
                    .border_1()
                    .border_color(token_alpha(p.accent_primary, 0.34))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent_primary)
                    .child(format!("{badge} unread")),
            );
        }

        let mut mark_all_btn = div()
            .id("notif-popover-mark-all-read")
            .h(px(24.0))
            .px(px(7.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if has_unread {
                p.text_secondary
            } else {
                p.text_muted
            })
            .whitespace_nowrap()
            .child("Mark all read");
        if has_unread {
            mark_all_btn = mark_all_btn
                .cursor_pointer()
                .hover(|s| s.bg(p.bg_hover).text_color(p.text_primary))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_mark_all_notifications_read(cx);
                }));
        } else {
            mark_all_btn = mark_all_btn.opacity(0.45);
        }

        let mut clear_all_btn = div()
            .id("notif-popover-clear-all")
            .h(px(24.0))
            .px(px(7.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if has_items {
                p.text_secondary
            } else {
                p.text_muted
            })
            .whitespace_nowrap()
            .child("Clear all");
        if has_items {
            clear_all_btn = clear_all_btn
                .cursor_pointer()
                .hover(|s| {
                    s.bg(p.status_negative_surface)
                        .text_color(p.status_negative_ink)
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_clear_all_notifications(cx);
                }));
        } else {
            clear_all_btn = clear_all_btn.opacity(0.45);
        }

        let settings_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "notif-popover-settings-btn",
                IconName::Settings,
                px(24.0),
                px(14.0),
                false,
                p,
            ),
            "Notification settings",
            p,
        )
        .on_click(cx.listener(|this, _event, window, cx| {
            this.state.notification_center.close();
            this.open_settings_modal(SettingsTab::Notifications, window, cx);
        }));

        let header = div()
            .w_full()
            .px(px(14.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(header_left)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .flex_shrink_0()
                    .child(mark_all_btn)
                    .child(clear_all_btn)
                    .child(settings_btn),
            );

        // Filter bar: All / Unread segmented toggle + category chips
        let mut read_toggle = div()
            .flex()
            .items_center()
            .p(px(2.0))
            .rounded(px(7.0))
            .bg(p.bg_deep)
            .border_1()
            .border_color(p.border_hairline)
            .gap(px(2.0));
        for filter in [NotificationReadFilter::All, NotificationReadFilter::Unread] {
            let active = active_read == filter;
            let label = match filter {
                NotificationReadFilter::All => "All".to_string(),
                NotificationReadFilter::Unread if nc.unread_count > 0 => {
                    format!(
                        "Unread ({})",
                        format_unread_badge_count(nc.unread_count).unwrap_or_default()
                    )
                }
                NotificationReadFilter::Unread => "Unread".to_string(),
            };
            read_toggle = read_toggle.child(
                div()
                    .id(match filter {
                        NotificationReadFilter::All => "notif-filter-read-all",
                        NotificationReadFilter::Unread => "notif-filter-read-unread",
                    })
                    .h(px(22.0))
                    .px(px(9.0))
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .bg(if active {
                        p.bg_raised
                    } else {
                        rgba(0x0000_0000)
                    })
                    .text_color(if active { p.text_primary } else { p.text_muted })
                    .hover(|s| if active { s } else { s.bg(p.bg_hover) })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.notification_center.set_read_filter(filter);
                        cx.notify();
                    }))
                    .child(label),
            );
        }

        let mut category_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(4.0));
        for (idx, cat_filter) in NotificationCategoryFilter::ALL.into_iter().enumerate() {
            let active = active_category == cat_filter;
            category_row = category_row.child(
                div()
                    .id(ElementId::named_usize("notif-filter-cat", idx))
                    .h(px(22.0))
                    .px(px(8.0))
                    .rounded_full()
                    .border_1()
                    .border_color(if active {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if active {
                        token_alpha(p.accent_primary, 0.16)
                    } else {
                        p.bg_raised
                    })
                    .hover(|s| {
                        s.bg(if active {
                            token_alpha(p.accent_primary, 0.22)
                        } else {
                            p.bg_hover
                        })
                    })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state
                            .notification_center
                            .set_category_filter(cat_filter);
                        cx.notify();
                    }))
                    .child(cat_filter.label()),
            );
        }

        let filter_bar = div()
            .w_full()
            .px(px(14.0))
            .py(px(9.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_col()
            .gap(px(7.0))
            .flex_shrink_0()
            .child(div().flex().items_center().child(read_toggle))
            .child(category_row);

        let mut card = div()
            .id("notification-center-popover")
            .absolute()
            .top(px(TITLEBAR_BAND_HEIGHT + POPOVER_TOP_GAP_PX))
            .right(px(NOTIFICATION_POPOVER_EDGE_MARGIN_PX))
            .w(px(popover_w))
            .max_h(px(popover_max_h))
            .bg(ui_kit::popover_menu_bg(p))
            .border_1()
            .border_color(p.border_strong)
            .rounded(px(12.0))
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .text_color(p.text_primary)
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(|_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(header);

        if master_muted && has_items {
            card = card.child(
                div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .min_w_0()
                            .child(icon(IconName::Bell, p.accent_amber_ink, px(13.0)))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.accent_amber_ink)
                                    .truncate()
                                    .child("Notifications are muted across all channels."),
                            ),
                    )
                    .child(
                        div()
                            .id("notif-popover-muted-settings-link")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .px(px(7.0))
                            .py(px(2.5))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(p.accent_amber_border)
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.accent_amber_ink)
                            .hover(|s| s.bg(p.accent_amber_hover))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.state.notification_center.close();
                                this.open_settings_modal(SettingsTab::Notifications, window, cx);
                            }))
                            .child("Settings"),
                    ),
            );
        }

        if let Some(err) = last_error {
            card = card.child(
                div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(7.0))
                    .border_b_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_shrink_0()
                    .child(icon(
                        IconName::AlertTriangle,
                        p.status_negative_ink,
                        px(13.0),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.0))
                            .text_color(p.status_negative_ink)
                            .child(err),
                    ),
            );
        }

        card = card.child(filter_bar);

        let mut list = div()
            .id("notification-center-list")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .flex()
            .flex_col();

        if let Some(empty) = empty_state {
            list = list.child(self.render_notification_empty_state(empty, p, cx));
        } else {
            for (idx, record) in visible_items.into_iter().enumerate() {
                list = list.child(self.render_notification_item_row(idx, record, now_ms, p, cx));
            }
        }

        card = card.child(list);

        div()
            .id("notification-center-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event, _window, cx| {
                    this.close_notification_center(cx);
                }),
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.close_notification_center(cx);
            }))
            .child(crate::motion::with_overlay_enter(
                card,
                "anim-notification-center-popover",
            ))
    }

    fn render_notification_empty_state(
        &self,
        empty: NotificationEmptyState,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let (icon_name, icon_color, title, desc) = match empty {
            NotificationEmptyState::MasterMutedEmpty => (
                IconName::Bell,
                p.accent_amber_ink,
                "Notifications are turned off",
                "Turn on notifications in Settings to capture session, git, workflow, and app update alerts.",
            ),
            NotificationEmptyState::NoNotifications => (
                IconName::Bell,
                p.text_muted,
                "No notifications yet",
                "Session updates, pull requests, workflows, and app updates will appear here.",
            ),
            NotificationEmptyState::AllCaughtUp => (
                IconName::CheckCircle,
                p.status_positive,
                "All caught up",
                "You have no unread notifications.",
            ),
            NotificationEmptyState::NoMatchingFilter => (
                IconName::Bell,
                p.text_muted,
                "No matching notifications",
                "No notifications match the selected read and category filters.",
            ),
        };

        let mut container = div()
            .w_full()
            .px(px(24.0))
            .py(px(36.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .child(
                div()
                    .w(px(38.0))
                    .h(px(38.0))
                    .rounded_full()
                    .bg(p.bg_raised)
                    .border_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(icon_name, icon_color, px(18.0))),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .text_center()
                    .child(desc),
            );

        match empty {
            NotificationEmptyState::MasterMutedEmpty => {
                container = container.child(
                    div()
                        .id("notif-empty-open-settings")
                        .mt(px(4.0))
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .bg(p.btn_primary_bg)
                        .hover(|s| s.bg(p.btn_primary_hover))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.btn_primary_ink)
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.state.notification_center.close();
                            this.open_settings_modal(SettingsTab::Notifications, window, cx);
                        }))
                        .child("Notification Settings"),
                );
            }
            NotificationEmptyState::AllCaughtUp => {
                container = container.child(
                    div()
                        .id("notif-empty-show-all")
                        .mt(px(4.0))
                        .h(px(25.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_strong)
                        .bg(p.bg_raised)
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.state
                                .notification_center
                                .set_read_filter(NotificationReadFilter::All);
                            cx.notify();
                        }))
                        .child("Show all"),
                );
            }
            NotificationEmptyState::NoMatchingFilter => {
                container = container.child(
                    div()
                        .id("notif-empty-reset-filters")
                        .mt(px(4.0))
                        .h(px(25.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_strong)
                        .bg(p.bg_raised)
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.state
                                .notification_center
                                .set_read_filter(NotificationReadFilter::All);
                            this.state
                                .notification_center
                                .set_category_filter(NotificationCategoryFilter::All);
                            cx.notify();
                        }))
                        .child("Reset filters"),
                );
            }
            NotificationEmptyState::NoNotifications => {}
        }

        container
    }

    fn render_notification_item_row(
        &self,
        idx: usize,
        record: NotificationRecord,
        now_ms: i64,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let unread = record.is_unread();
        let sev = notification_severity_colors(record.severity, p);
        let item_icon = notification_item_icon(record.kind, record.severity);
        let title = format_notification_title(&record);
        let subtitle = format_notification_subtitle(&record);
        let body = truncate_notification_body(&record.body, NOTIFICATION_PREVIEW_MAX_CHARS);
        let rel_time = format_relative_time(record.created_at_ms, now_ms);
        let category_label = record.category.display_label();
        let id_for_read = record.id.clone();
        let id_for_delete = record.id.clone();
        let record_for_click = record;

        let mut content = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.5))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .min_w_0()
                            .flex_1()
                            .when(unread, |el| {
                                el.child(ui_kit::status_dot(sev.accent, px(6.5)))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(if unread {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if unread {
                                        p.text_primary
                                    } else {
                                        p.text_secondary
                                    })
                                    .child(title),
                            ),
                    )
                    .when(!rel_time.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .text_color(p.text_muted)
                                .child(rel_time),
                        )
                    }),
            );

        let mut meta_row = div().flex().items_center().gap(px(6.0)).min_w_0().child(
            div()
                .flex_shrink_0()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(p.bg_raised)
                .border_1()
                .border_color(p.border_hairline)
                .text_size(px(9.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_muted)
                .child(category_label),
        );
        if let Some(sub) = subtitle {
            meta_row = meta_row.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child(sub),
            );
        }
        content = content.child(meta_row);

        if let Some(preview) = body {
            content = content.child(
                div()
                    .w_full()
                    .text_size(px(11.5))
                    .text_color(p.text_secondary)
                    .child(preview),
            );
        }

        let mut actions = div().flex().items_center().gap(px(2.0)).flex_shrink_0();
        if unread {
            let mark_btn = ui_kit::with_tooltip(
                ui_kit::icon_button(
                    ElementId::named_usize("notif-item-mark-read", idx),
                    IconName::Check,
                    px(22.0),
                    px(12.5),
                    false,
                    p,
                ),
                "Mark as read",
                p,
            )
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                this.handle_mark_notification_read(&id_for_read, cx);
            }));
            actions = actions.child(mark_btn);
        }
        let delete_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                ElementId::named_usize("notif-item-delete", idx),
                IconName::Trash,
                px(22.0),
                px(12.5),
                false,
                p,
            ),
            "Delete",
            p,
        )
        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
            cx.stop_propagation();
        })
        .on_click(cx.listener(move |this, _event, _window, cx| {
            cx.stop_propagation();
            this.handle_delete_notification(&id_for_delete, cx);
        }));
        actions = actions.child(delete_btn);

        let leading = div()
            .w(px(26.0))
            .h(px(26.0))
            .rounded(px(7.0))
            .bg(sev.surface)
            .border_1()
            .border_color(sev.border)
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .child(icon(item_icon, sev.ink, px(13.5)));

        div()
            .id(ElementId::named_usize("notif-item", idx))
            .relative()
            .w_full()
            .px(px(12.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(if unread {
                token_alpha(sev.accent, 0.06)
            } else {
                rgba(0x0000_0000)
            })
            .hover(|s| s.bg(p.bg_hover))
            .cursor_pointer()
            .flex()
            .items_start()
            .gap(px(9.0))
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.handle_click_notification_item(record_for_click.clone(), window, cx);
            }))
            .when(unread, |el| {
                el.child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .w(px(2.5))
                        .bg(sev.accent),
                )
            })
            .child(leading)
            .child(content)
            .child(actions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::notifications::NotificationPreferences;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DB_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDb {
        dir: PathBuf,
        store: SettingsStore,
    }

    impl TempDb {
        fn new(label: &str) -> Self {
            let id = TEST_DB_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-notif-view-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let store = SettingsStore::open(dir.join("state.db")).expect("open test state.db");
            Self { dir, store }
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    struct MockCenterSink {
        inner: Mutex<MockCenterInner>,
        fail_with: Option<String>,
    }

    struct MockCenterInner {
        items: Vec<NotificationRecord>,
        last_action: Option<String>,
    }

    impl MockCenterSink {
        fn with_items(items: Vec<NotificationRecord>) -> Self {
            Self {
                inner: Mutex::new(MockCenterInner {
                    items,
                    last_action: None,
                }),
                fail_with: None,
            }
        }

        fn failing(msg: &str) -> Self {
            Self {
                inner: Mutex::new(MockCenterInner {
                    items: Vec::new(),
                    last_action: None,
                }),
                fail_with: Some(msg.to_string()),
            }
        }

        fn err(&self) -> Result<(), CoreError> {
            if let Some(ref msg) = self.fail_with {
                Err(CoreError::Sqlite(msg.clone()))
            } else {
                Ok(())
            }
        }
    }

    impl NotificationCenterSink for MockCenterSink {
        fn list_notifications(
            &self,
            _filter: &NotificationListFilter,
        ) -> Result<Vec<NotificationRecord>, CoreError> {
            self.err()?;
            Ok(self.inner.lock().unwrap().items.clone())
        }

        fn get_notification(&self, id: &str) -> Result<Option<NotificationRecord>, CoreError> {
            self.err()?;
            Ok(self
                .inner
                .lock()
                .unwrap()
                .items
                .iter()
                .find(|r| r.id == id)
                .cloned())
        }

        fn unread_notification_count(&self) -> Result<usize, CoreError> {
            self.err()?;
            Ok(self
                .inner
                .lock()
                .unwrap()
                .items
                .iter()
                .filter(|r| r.is_unread())
                .count())
        }

        fn mark_notification_read(&self, id: &str) -> Result<bool, CoreError> {
            self.err()?;
            let mut g = self.inner.lock().unwrap();
            g.last_action = Some(format!("mark_read:{id}"));
            if let Some(item) = g.items.iter_mut().find(|r| r.id == id && r.is_unread()) {
                item.read_at_ms = Some(999);
                return Ok(true);
            }
            Ok(false)
        }

        fn mark_all_notifications_read(&self) -> Result<usize, CoreError> {
            self.err()?;
            let mut g = self.inner.lock().unwrap();
            g.last_action = Some("mark_all".to_string());
            let mut n = 0;
            for item in &mut g.items {
                if item.read_at_ms.is_none() {
                    item.read_at_ms = Some(999);
                    n += 1;
                }
            }
            Ok(n)
        }

        fn delete_notification(&self, id: &str) -> Result<bool, CoreError> {
            self.err()?;
            let mut g = self.inner.lock().unwrap();
            g.last_action = Some(format!("delete:{id}"));
            let before = g.items.len();
            g.items.retain(|r| r.id != id);
            Ok(g.items.len() != before)
        }

        fn clear_notifications(&self) -> Result<usize, CoreError> {
            self.err()?;
            let mut g = self.inner.lock().unwrap();
            g.last_action = Some("clear".to_string());
            let n = g.items.len();
            g.items.clear();
            Ok(n)
        }
    }

    fn make_record(
        id: &str,
        kind: NotificationKind,
        target: Option<NotificationTarget>,
        read_at_ms: Option<i64>,
    ) -> NotificationRecord {
        NotificationRecord {
            id: id.to_string(),
            category: kind.category(),
            kind,
            severity: kind.default_severity(),
            title: format!("Title {id}"),
            subtitle: None,
            body: format!("Body {id}"),
            project_name: Some("agent-desk".to_string()),
            target,
            dedupe_key: None,
            created_at_ms: 10_000,
            read_at_ms,
        }
    }

    #[test]
    fn bell_tooltip_and_popover_size_handle_edge_viewports() {
        assert_eq!(notification_bell_tooltip(0, false), "Notifications (muted)");
        assert_eq!(notification_bell_tooltip(5, false), "Notifications (muted)");
        assert_eq!(notification_bell_tooltip(0, true), "Notifications");
        assert_eq!(
            notification_bell_tooltip(1, true),
            "Notifications (1 unread)"
        );
        assert_eq!(
            notification_bell_tooltip(12, true),
            "Notifications (12 unread)"
        );

        let (w, h) = compute_notification_popover_size(1280.0, 820.0);
        assert_eq!(w, NOTIFICATION_POPOVER_WIDTH_PX);
        assert_eq!(h, NOTIFICATION_POPOVER_MAX_HEIGHT_PX);

        let (narrow_w, short_h) = compute_notification_popover_size(320.0, 340.0);
        assert_eq!(narrow_w, 300.0);
        assert!((240.0..=260.0).contains(&short_h));

        let (nan_w, nan_h) = compute_notification_popover_size(f32::NAN, f32::INFINITY);
        assert_eq!(nan_w, NOTIFICATION_POPOVER_WIDTH_PX);
        assert_eq!(nan_h, NOTIFICATION_POPOVER_MAX_HEIGHT_PX);
    }

    #[test]
    fn icon_severity_title_subtitle_and_utf8_truncation() {
        assert_eq!(
            notification_item_icon(NotificationKind::SessionDone, NotificationSeverity::Success),
            IconName::CheckCircle
        );
        assert_eq!(
            notification_item_icon(NotificationKind::SessionError, NotificationSeverity::Error),
            IconName::XCircle
        );
        assert_eq!(
            notification_item_icon(
                NotificationKind::SessionPermission,
                NotificationSeverity::Warning
            ),
            IconName::ShieldCheck
        );
        assert_eq!(
            notification_item_icon(NotificationKind::GitNewPr, NotificationSeverity::Info),
            IconName::GitPullRequest
        );
        assert_eq!(
            notification_item_icon(
                NotificationKind::WorkflowCheckpoint,
                NotificationSeverity::Warning
            ),
            IconName::AlertTriangle
        );
        assert_eq!(
            notification_item_icon(NotificationKind::WorkflowStatus, NotificationSeverity::Info),
            IconName::Workflow
        );
        assert_eq!(
            notification_item_icon(
                NotificationKind::AutomationStatus,
                NotificationSeverity::Info
            ),
            IconName::Clock
        );
        assert_eq!(
            notification_item_icon(NotificationKind::AppUpdate, NotificationSeverity::Info),
            IconName::Download
        );

        let dark = theme::palette(theme::ColorSchemeId::Default, theme::ThemeMode::Dark);
        let light = theme::palette(theme::ColorSchemeId::Default, theme::ThemeMode::Light);
        for sev in [
            NotificationSeverity::Info,
            NotificationSeverity::Success,
            NotificationSeverity::Warning,
            NotificationSeverity::Error,
        ] {
            assert!(notification_severity_colors(sev, dark).accent.a > 0.0);
            assert!(notification_severity_colors(sev, light).accent.a > 0.0);
        }

        let mut rec = make_record("1", NotificationKind::GitNewPr, None, None);
        rec.title = "   ".to_string();
        assert_eq!(format_notification_title(&rec), "New pull request");
        rec.project_name = Some("agent-desk".to_string());
        rec.subtitle = Some("Fix login".to_string());
        assert_eq!(
            format_notification_subtitle(&rec).as_deref(),
            Some("agent-desk · Fix login")
        );
        rec.subtitle = Some("agent-desk · Already prefixed".to_string());
        assert_eq!(
            format_notification_subtitle(&rec).as_deref(),
            Some("agent-desk · Already prefixed")
        );
        rec.subtitle = Some("agent-desk".to_string());
        assert_eq!(
            format_notification_subtitle(&rec).as_deref(),
            Some("agent-desk")
        );

        assert_eq!(truncate_notification_body("   \n\t ", 40), None);
        assert_eq!(truncate_notification_body("hello", 0), None);
        assert_eq!(
            truncate_notification_body("  xin   chào\nviệt nam  ", 50).as_deref(),
            Some("xin chào việt nam")
        );
        let truncated = truncate_notification_body("Thông báo cập nhật phiên bản mới 🚀🔥🎉", 12)
            .expect("truncated text");
        assert!(truncated.ends_with('…'));
        assert!(truncated.chars().count() <= 12);
    }

    #[test]
    fn resolve_empty_state_covers_all_variants() {
        let mut st = NotificationCenterState::default();
        assert_eq!(
            resolve_notification_empty_state(&st),
            Some(NotificationEmptyState::NoNotifications)
        );
        st.preferences.enabled = false;
        assert_eq!(
            resolve_notification_empty_state(&st),
            Some(NotificationEmptyState::MasterMutedEmpty)
        );

        st.preferences.enabled = true;
        st.apply_snapshot(
            vec![make_record(
                "r1",
                NotificationKind::GitNewPr,
                None,
                Some(10),
            )],
            0,
        );
        assert_eq!(resolve_notification_empty_state(&st), None);

        st.set_read_filter(NotificationReadFilter::Unread);
        assert_eq!(
            resolve_notification_empty_state(&st),
            Some(NotificationEmptyState::AllCaughtUp)
        );

        st.set_category_filter(NotificationCategoryFilter::Update);
        assert_eq!(
            resolve_notification_empty_state(&st),
            Some(NotificationEmptyState::NoMatchingFilter)
        );
    }

    #[test]
    fn resolve_routes_covers_all_targets_and_kind_fallbacks() {
        assert_eq!(
            resolve_notification_target_route(&NotificationTarget::Session {
                session_id: " s-1 ".to_string(),
                subagent_id: Some(" sub-2 ".to_string()),
            }),
            DesktopNotificationRoute::Session {
                session_id: "s-1".to_string(),
                subagent_id: Some("sub-2".to_string()),
            }
        );
        assert_eq!(
            resolve_notification_target_route(&NotificationTarget::Session {
                session_id: "s-1".to_string(),
                subagent_id: None,
            }),
            DesktopNotificationRoute::Session {
                session_id: "s-1".to_string(),
                subagent_id: None,
            }
        );
        assert_eq!(
            resolve_notification_target_route(&NotificationTarget::Session {
                session_id: "   ".to_string(),
                subagent_id: Some("sub".to_string()),
            }),
            DesktopNotificationRoute::Chat
        );
        assert_eq!(
            resolve_notification_target_route(&NotificationTarget::PullRequest {
                repo_id: "repo-1".to_string(),
                number: 42,
            }),
            DesktopNotificationRoute::PullRequest {
                repo_id: Some("repo-1".to_string()),
                number: Some(42),
            }
        );
        assert_eq!(
            resolve_notification_target_route(&NotificationTarget::PullRequest {
                repo_id: "repo-1".to_string(),
                number: 0,
            }),
            DesktopNotificationRoute::PullRequest {
                repo_id: None,
                number: None,
            }
        );
        assert_eq!(
            resolve_notification_target_route(&NotificationTarget::WorkflowRun {
                run_id: "run-1".to_string(),
                feature_id: Some(" feat-9 ".to_string()),
                session_id: Some("s-1".to_string()),
            }),
            DesktopNotificationRoute::Feature {
                feature_id: "feat-9".to_string(),
            }
        );
        assert_eq!(
            resolve_notification_target_route(&NotificationTarget::WorkflowRun {
                run_id: " run-2 ".to_string(),
                feature_id: None,
                session_id: None,
            }),
            DesktopNotificationRoute::WorkflowRuns {
                run_id: Some("run-2".to_string()),
            }
        );
        assert_eq!(
            resolve_notification_target_route(&NotificationTarget::AutomationJob {
                job_id: "job-1".to_string(),
                run_id: Some("run-9".to_string()),
                session_id: Some("s-9".to_string()),
            }),
            DesktopNotificationRoute::AutomationSchedules
        );
        assert_eq!(
            resolve_notification_target_route(&NotificationTarget::AppUpdate {
                version: "0.9.0".to_string(),
            }),
            DesktopNotificationRoute::SettingsGeneral
        );

        let fallback_cases = [
            (
                NotificationKind::GitNewPr,
                DesktopNotificationRoute::PullRequest {
                    repo_id: None,
                    number: None,
                },
            ),
            (
                NotificationKind::WorkflowCheckpoint,
                DesktopNotificationRoute::WorkflowRuns { run_id: None },
            ),
            (
                NotificationKind::WorkflowStatus,
                DesktopNotificationRoute::WorkflowRuns { run_id: None },
            ),
            (
                NotificationKind::AutomationStatus,
                DesktopNotificationRoute::AutomationSchedules,
            ),
            (
                NotificationKind::AppUpdate,
                DesktopNotificationRoute::SettingsGeneral,
            ),
            (
                NotificationKind::SessionDone,
                DesktopNotificationRoute::Chat,
            ),
            (
                NotificationKind::SessionError,
                DesktopNotificationRoute::Chat,
            ),
            (
                NotificationKind::SessionPermission,
                DesktopNotificationRoute::Chat,
            ),
        ];
        for (kind, expected) in fallback_cases {
            let rec = make_record("x", kind, None, None);
            assert_eq!(resolve_notification_record_route(&rec), expected);
        }
    }

    #[test]
    fn mock_sink_persistence_handles_hydrate_mutations_lookup_and_errors() {
        let seed = vec![
            make_record("a", NotificationKind::SessionDone, None, None),
            make_record("b", NotificationKind::GitNewPr, None, None),
        ];
        let sink = MockCenterSink::with_items(seed);
        let mut st = NotificationCenterState::default();

        hydrate_notification_center_snapshot(&mut st, Some(&sink), None, None);
        assert_eq!(st.items.len(), 2);
        assert_eq!(st.unread_count, 2);

        let found = find_notification_record_with_fallback(&st, "b", Some(&sink), None);
        assert_eq!(found.map(|r| r.id), Some("b".to_string()));

        mark_notification_read_persisted(&mut st, "a", 500, Some(&sink), None);
        assert_eq!(st.unread_count, 1);
        assert!(st.find_by_id("a").unwrap().is_read());

        delete_notification_persisted(&mut st, "b", Some(&sink), None);
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.unread_count, 0);

        sink.inner.lock().unwrap().items.push(make_record(
            "c",
            NotificationKind::AppUpdate,
            None,
            None,
        ));
        hydrate_notification_center_snapshot(&mut st, Some(&sink), None, None);
        assert_eq!(st.unread_count, 1);
        mark_all_notifications_read_persisted(&mut st, 700, Some(&sink), None);
        assert_eq!(st.unread_count, 0);

        clear_notifications_persisted(&mut st, Some(&sink), None);
        assert!(st.items.is_empty());

        let failing = MockCenterSink::failing("boom");
        hydrate_notification_center_snapshot(&mut st, Some(&failing), None, Some(4));
        assert_eq!(st.unread_count, 4);
        assert!(st.last_error.as_deref().unwrap().contains("boom"));
    }

    #[test]
    fn offline_store_publish_dedupes_gates_preferences_and_round_trips_crud() {
        let db = TempDb::new("offline");
        let mut st = NotificationCenterState::default();

        // Publish turn done + dedupe within TTL.
        let done_input = build_offline_turn_notification_input(
            "s-1",
            "My Task",
            "agent-desk",
            None,
            Some("All tests pass"),
            10_000,
        );
        let done =
            publish_notification_offline(&mut st, done_input.clone(), 10_000, Some(&db.store))
                .expect("first done saved");
        assert_eq!(done.dedupe_key.as_deref(), Some("session-done:s-1"));
        assert!(
            publish_notification_offline(&mut st, done_input, 11_000, Some(&db.store)).is_none()
        );

        // Publish permission with parent subagent routing + exact dedupe.
        let perm = PendingPermissionInfo {
            id: "perm-9".to_string(),
            session_id: "sub-1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "cargo test".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 12_000,
            questions: Vec::new(),
            parent_session_id: Some("root-1".to_string()),
            subagent_name: Some("worker".to_string()),
        };
        let perm_input =
            build_offline_permission_notification_input(&perm, Some("agent-desk"), 12_000);
        let perm_rec =
            publish_notification_offline(&mut st, perm_input.clone(), 12_000, Some(&db.store))
                .expect("perm saved");
        assert_eq!(
            perm_rec.target,
            Some(NotificationTarget::Session {
                session_id: "root-1".to_string(),
                subagent_id: Some("sub-1".to_string()),
            })
        );
        assert!(
            publish_notification_offline(&mut st, perm_input, 999_000, Some(&db.store)).is_none()
        );

        // Publish app update + exact dedupe + version normalization.
        assert!(build_app_update_notification_input("  v  ", None, 1).is_none());
        let upd_v = build_app_update_notification_input("v0.9.0", Some("Release notes"), 13_000)
            .expect("valid update input");
        let upd_rec = publish_notification_offline(&mut st, upd_v, 13_000, Some(&db.store))
            .expect("update saved");
        assert_eq!(upd_rec.dedupe_key.as_deref(), Some("app-update:0.9.0"));
        let upd_dup = build_app_update_notification_input("0.9.0", Some("Duplicate"), 999_000)
            .expect("valid update dup input");
        assert!(publish_notification_offline(&mut st, upd_dup, 999_000, Some(&db.store)).is_none());

        // Preference gating suppresses disabled kind.
        st.apply_preferences(NotificationPreferences {
            app_update: false,
            ..NotificationPreferences::default()
        });
        let blocked = build_app_update_notification_input("1.0.0", Some("Blocked"), 14_000)
            .expect("valid blocked input");
        assert!(publish_notification_offline(&mut st, blocked, 14_000, Some(&db.store)).is_none());

        // Hydrate fresh state from SQLite store.
        let mut hydrated = NotificationCenterState::default();
        hydrate_notification_center_snapshot(&mut hydrated, None, Some(&db.store), None);
        assert_eq!(hydrated.items.len(), 3);
        assert_eq!(hydrated.unread_count, 3);

        // Lookup off-memory record directly from SettingsStore.
        let empty_mem = NotificationCenterState::default();
        assert_eq!(
            find_notification_record_with_fallback(&empty_mem, &perm_rec.id, None, Some(&db.store))
                .map(|r| r.id),
            Some(perm_rec.id.clone())
        );

        mark_notification_read_persisted(&mut hydrated, &done.id, 15_000, None, Some(&db.store));
        assert_eq!(hydrated.unread_count, 2);
        delete_notification_persisted(&mut hydrated, &perm_rec.id, None, Some(&db.store));
        assert_eq!(hydrated.unread_count, 1);
        mark_all_notifications_read_persisted(&mut hydrated, 16_000, None, Some(&db.store));
        assert_eq!(hydrated.unread_count, 0);
        clear_notifications_persisted(&mut hydrated, None, Some(&db.store));
        assert!(hydrated.items.is_empty());
        assert_eq!(db.store.unread_notification_count().unwrap(), 0);

        // In-memory fallback (no sink, no store).
        let mut mem = NotificationCenterState::default();
        let mem_in = build_app_update_notification_input("2.0.0", Some("Mem"), 20_000).unwrap();
        assert!(publish_notification_offline(&mut mem, mem_in, 20_000, None).is_some());
        assert_eq!(mem.items.len(), 1);
        assert_eq!(mem.unread_count, 1);
        let mem_id = mem.items[0].id.clone();
        mark_notification_read_persisted(&mut mem, &mem_id, 21_000, None, None);
        assert_eq!(mem.unread_count, 0);
    }
}
