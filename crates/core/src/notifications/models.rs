use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::models::{
    deserialize_null_default, deserialize_opt_timestamp_ms, deserialize_timestamp_ms,
};

/// Default PWA hash route opened when a notification has no specific target.
pub const DEFAULT_PWA_HASH_URL: &str = "/#/";

/// Maximum Unicode scalar character length for a stored notification title.
pub const MAX_NOTIFICATION_TITLE_CHARS: usize = 160;

/// Maximum Unicode scalar character length for a stored notification subtitle.
pub const MAX_NOTIFICATION_SUBTITLE_CHARS: usize = 120;

/// Maximum Unicode scalar character length for a stored notification body.
pub const MAX_NOTIFICATION_BODY_CHARS: usize = 500;

/// Default page size applied when listing notifications without an explicit limit.
pub const DEFAULT_NOTIFICATION_LIST_LIMIT: usize = 50;

/// Hard upper bound on page size when listing notifications.
pub const MAX_NOTIFICATION_LIST_LIMIT: usize = 200;

static NOTIFICATION_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Generates a process-unique monotonic notification ID keyed by epoch milliseconds.
pub fn generate_notification_id(now_ms: i64) -> String {
    let seq = NOTIFICATION_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("notif-{:x}-{seq:016x}", now_ms.max(0))
}

/// Top-level grouping for notifications displayed in the Notification Center and settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationCategory {
    Session,
    Git,
    Workflow,
    Update,
}

impl NotificationCategory {
    /// All supported v1 notification categories in display order.
    pub const ALL: [Self; 4] = [Self::Session, Self::Git, Self::Workflow, Self::Update];

    /// Returns the wire-format snake_case identifier for this category.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Git => "git",
            Self::Workflow => "workflow",
            Self::Update => "update",
        }
    }

    /// Parses a category identifier case-insensitively after trimming whitespace.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "session" => Some(Self::Session),
            "git" => Some(Self::Git),
            "workflow" => Some(Self::Workflow),
            "update" => Some(Self::Update),
            _ => None,
        }
    }

    /// Human-readable label for UI display.
    pub fn display_label(self) -> &'static str {
        match self {
            Self::Session => "Session",
            Self::Git => "Git",
            Self::Workflow => "Workflow",
            Self::Update => "Update",
        }
    }

    /// Returns all [`NotificationKind`] variants belonging to this category.
    pub fn kinds(self) -> &'static [NotificationKind] {
        match self {
            Self::Session => &[
                NotificationKind::SessionDone,
                NotificationKind::SessionError,
                NotificationKind::SessionPermission,
            ],
            Self::Git => &[NotificationKind::GitNewPr],
            Self::Workflow => &[
                NotificationKind::WorkflowCheckpoint,
                NotificationKind::WorkflowStatus,
                NotificationKind::AutomationStatus,
            ],
            Self::Update => &[NotificationKind::AppUpdate],
        }
    }
}

/// Specific event kind that triggered a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    SessionDone,
    SessionError,
    SessionPermission,
    GitNewPr,
    WorkflowCheckpoint,
    WorkflowStatus,
    AutomationStatus,
    AppUpdate,
}

impl NotificationKind {
    /// All supported v1 notification kinds in display order.
    pub const ALL: [Self; 8] = [
        Self::SessionDone,
        Self::SessionError,
        Self::SessionPermission,
        Self::GitNewPr,
        Self::WorkflowCheckpoint,
        Self::WorkflowStatus,
        Self::AutomationStatus,
        Self::AppUpdate,
    ];

    /// Returns the wire-format snake_case identifier for this kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionDone => "session_done",
            Self::SessionError => "session_error",
            Self::SessionPermission => "session_permission",
            Self::GitNewPr => "git_new_pr",
            Self::WorkflowCheckpoint => "workflow_checkpoint",
            Self::WorkflowStatus => "workflow_status",
            Self::AutomationStatus => "automation_status",
            Self::AppUpdate => "app_update",
        }
    }

    /// Parses a kind identifier case-insensitively after trimming whitespace.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "session_done" => Some(Self::SessionDone),
            "session_error" => Some(Self::SessionError),
            "session_permission" => Some(Self::SessionPermission),
            "git_new_pr" => Some(Self::GitNewPr),
            "workflow_checkpoint" => Some(Self::WorkflowCheckpoint),
            "workflow_status" => Some(Self::WorkflowStatus),
            "automation_status" => Some(Self::AutomationStatus),
            "app_update" => Some(Self::AppUpdate),
            _ => None,
        }
    }

    /// Returns the parent [`NotificationCategory`] for this event kind.
    pub fn category(self) -> NotificationCategory {
        match self {
            Self::SessionDone | Self::SessionError | Self::SessionPermission => {
                NotificationCategory::Session
            }
            Self::GitNewPr => NotificationCategory::Git,
            Self::WorkflowCheckpoint | Self::WorkflowStatus | Self::AutomationStatus => {
                NotificationCategory::Workflow
            }
            Self::AppUpdate => NotificationCategory::Update,
        }
    }

    /// Returns the default severity associated with this event kind.
    pub fn default_severity(self) -> NotificationSeverity {
        match self {
            Self::SessionDone => NotificationSeverity::Success,
            Self::SessionError => NotificationSeverity::Error,
            Self::SessionPermission | Self::WorkflowCheckpoint => NotificationSeverity::Warning,
            Self::GitNewPr | Self::WorkflowStatus | Self::AutomationStatus | Self::AppUpdate => {
                NotificationSeverity::Info
            }
        }
    }

    /// Fallback English title used when a notification record or banner has an empty title.
    pub fn default_title(self) -> &'static str {
        match self {
            Self::SessionDone => "Agent completed",
            Self::SessionError => "Agent error",
            Self::SessionPermission => "Approval needed",
            Self::GitNewPr => "New pull request",
            Self::WorkflowCheckpoint => "Workflow checkpoint",
            Self::WorkflowStatus => "Workflow update",
            Self::AutomationStatus => "Automation update",
            Self::AppUpdate => "Update available",
        }
    }

    /// Fallback English body used when a notification banner has an empty body.
    pub fn default_body(self) -> &'static str {
        match self {
            Self::SessionDone => "Session finished and is ready for review.",
            Self::SessionError => "The agent stopped with an error.",
            Self::SessionPermission => "Permission required to continue.",
            Self::GitNewPr => "A new pull request is available for review.",
            Self::WorkflowCheckpoint => "Workflow is waiting for confirmation.",
            Self::WorkflowStatus => "Workflow run status changed.",
            Self::AutomationStatus => "Automation job status changed.",
            Self::AppUpdate => "A new version of Agent Desk is available.",
        }
    }
}

/// Visual severity tone of a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationSeverity {
    #[default]
    Info,
    Success,
    Warning,
    Error,
}

impl NotificationSeverity {
    /// Returns the wire-format snake_case identifier for this severity.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    /// Parses a severity identifier case-insensitively after trimming whitespace.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "info" => Some(Self::Info),
            "success" => Some(Self::Success),
            "warning" => Some(Self::Warning),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// Typed deep-link destination attached to a notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum NotificationTarget {
    Session {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_id: Option<String>,
    },
    PullRequest {
        repo_id: String,
        number: i64,
    },
    WorkflowRun {
        run_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feature_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    AutomationJob {
        job_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    AppUpdate {
        version: String,
    },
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

fn trimmed_non_empty(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

impl NotificationTarget {
    /// Converts this typed deep-link target into its corresponding PWA hash URL.
    pub fn to_pwa_hash_url(&self) -> String {
        match self {
            Self::Session {
                session_id,
                subagent_id,
            } => {
                let Some(sid) = trimmed_non_empty(session_id) else {
                    return DEFAULT_PWA_HASH_URL.to_string();
                };
                if let Some(sub) = subagent_id.as_deref().and_then(trimmed_non_empty) {
                    format!(
                        "/#/session/{}/subagent/{}",
                        encode_uri_component(sid),
                        encode_uri_component(sub)
                    )
                } else {
                    format!("/#/session/{}", encode_uri_component(sid))
                }
            }
            Self::PullRequest { repo_id, number } => {
                if let Some(repo) = trimmed_non_empty(repo_id)
                    && *number > 0
                {
                    format!("/#/prs/{}/{}", encode_uri_component(repo), number)
                } else {
                    "/#/prs".to_string()
                }
            }
            Self::WorkflowRun {
                run_id,
                feature_id,
                session_id,
            } => {
                if let Some(fid) = feature_id.as_deref().and_then(trimmed_non_empty) {
                    format!("/#/features?feature={}", encode_uri_component(fid))
                } else if let Some(sid) = session_id.as_deref().and_then(trimmed_non_empty) {
                    format!("/#/session/{}", encode_uri_component(sid))
                } else if let Some(rid) = trimmed_non_empty(run_id) {
                    format!("/#/workflows?tab=runs&run={}", encode_uri_component(rid))
                } else {
                    "/#/workflows?tab=runs".to_string()
                }
            }
            Self::AutomationJob {
                job_id,
                run_id: _,
                session_id,
            } => {
                if let Some(sid) = session_id.as_deref().and_then(trimmed_non_empty) {
                    format!("/#/session/{}", encode_uri_component(sid))
                } else if let Some(jid) = trimmed_non_empty(job_id) {
                    format!(
                        "/#/workflows?tab=schedules&job={}",
                        encode_uri_component(jid)
                    )
                } else {
                    "/#/workflows?tab=schedules".to_string()
                }
            }
            Self::AppUpdate { version } => {
                if let Some(ver) = trimmed_non_empty(version) {
                    format!(
                        "/#/settings?tab=updates&version={}",
                        encode_uri_component(ver)
                    )
                } else {
                    "/#/settings?tab=updates".to_string()
                }
            }
        }
    }

    /// Returns the trimmed non-empty session ID associated with this target, if any.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Session { session_id, .. } => trimmed_non_empty(session_id),
            Self::WorkflowRun { session_id, .. } | Self::AutomationJob { session_id, .. } => {
                session_id.as_deref().and_then(trimmed_non_empty)
            }
            Self::PullRequest { .. } | Self::AppUpdate { .. } => None,
        }
    }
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

fn normalize_optional_field(raw: Option<String>, max_chars: Option<usize>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty() {
        return None;
    }
    Some(match max_chars {
        Some(limit) => truncate_chars_utf8(&trimmed, limit),
        None => trimmed,
    })
}

/// Persisted notification entry shown in the desktop and PWA Notification Centers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRecord {
    pub id: String,
    pub category: NotificationCategory,
    pub kind: NotificationKind,
    #[serde(default)]
    pub severity: NotificationSeverity,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<NotificationTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedupe_key: Option<String>,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub created_at_ms: i64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub read_at_ms: Option<i64>,
}

impl NotificationRecord {
    /// Returns `true` when this notification has been marked as read.
    pub fn is_read(&self) -> bool {
        self.read_at_ms.is_some()
    }

    /// Returns `true` when this notification is still unread.
    pub fn is_unread(&self) -> bool {
        self.read_at_ms.is_none()
    }

    /// Returns the PWA hash URL derived from `target`, or [`DEFAULT_PWA_HASH_URL`] when absent.
    pub fn pwa_hash_url(&self) -> String {
        self.target
            .as_ref()
            .map(NotificationTarget::to_pwa_hash_url)
            .unwrap_or_else(|| DEFAULT_PWA_HASH_URL.to_string())
    }
}

/// Input payload used to create and normalize a new [`NotificationRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewNotificationInput {
    pub kind: NotificationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<NotificationSeverity>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<NotificationTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedupe_key: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub created_at_ms: Option<i64>,
}

impl NewNotificationInput {
    /// Returns the category derived from `self.kind`.
    pub fn category(&self) -> NotificationCategory {
        self.kind.category()
    }

    /// Returns the explicit severity if provided, or the default severity for `self.kind`.
    pub fn effective_severity(&self) -> NotificationSeverity {
        self.severity
            .unwrap_or_else(|| self.kind.default_severity())
    }

    /// Normalizes fields and constructs an unread [`NotificationRecord`].
    pub fn into_record(self, id: String, now_ms: i64) -> NotificationRecord {
        let category = self.kind.category();
        let severity = self.effective_severity();
        let trimmed_title = self.title.trim();
        let title = if trimmed_title.is_empty() {
            self.kind.default_title().to_string()
        } else {
            truncate_chars_utf8(trimmed_title, MAX_NOTIFICATION_TITLE_CHARS)
        };
        let subtitle =
            normalize_optional_field(self.subtitle, Some(MAX_NOTIFICATION_SUBTITLE_CHARS));
        let body = truncate_chars_utf8(self.body.trim(), MAX_NOTIFICATION_BODY_CHARS);
        let project_name = normalize_optional_field(self.project_name, None);
        let dedupe_key = normalize_optional_field(self.dedupe_key, None);
        let created_at_ms = self.created_at_ms.filter(|&ts| ts > 0).unwrap_or(now_ms);

        NotificationRecord {
            id,
            category,
            kind: self.kind,
            severity,
            title,
            subtitle,
            body,
            project_name,
            target: self.target,
            dedupe_key,
            created_at_ms,
            read_at_ms: None,
        }
    }
}

/// Filter and cursor pagination criteria for listing stored notifications.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NotificationListFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<NotificationCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<NotificationKind>,
    #[serde(default)]
    pub unread_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub before_created_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_id: Option<String>,
}

impl NotificationListFilter {
    /// Returns the clamped page limit within `1..=MAX_NOTIFICATION_LIST_LIMIT`.
    pub fn effective_limit(&self) -> usize {
        self.limit
            .unwrap_or(DEFAULT_NOTIFICATION_LIST_LIMIT)
            .clamp(1, MAX_NOTIFICATION_LIST_LIMIT)
    }

    /// Returns `true` when `record` satisfies all filter and reverse-chronological cursor rules.
    pub fn matches(&self, record: &NotificationRecord) -> bool {
        if let Some(category) = self.category
            && record.category != category
        {
            return false;
        }
        if let Some(kind) = self.kind
            && record.kind != kind
        {
            return false;
        }
        if self.unread_only && record.is_read() {
            return false;
        }
        if let Some(before_ts) = self.before_created_at_ms {
            if record.created_at_ms > before_ts {
                return false;
            }
            if record.created_at_ms == before_ts {
                let Some(before_id) = self.before_id.as_deref().and_then(trimmed_non_empty) else {
                    return false;
                };
                if record.id.as_str() >= before_id {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn categories_partition_all_kinds_and_roundtrip_wire_names() {
        let mut seen = HashSet::new();
        for category in NotificationCategory::ALL {
            assert_eq!(
                NotificationCategory::parse(&format!(" {} ", category.as_str().to_uppercase())),
                Some(category)
            );
            assert!(!category.display_label().is_empty());
            for kind in category.kinds() {
                assert_eq!(kind.category(), category);
                assert!(seen.insert(*kind), "duplicate kind {kind:?} in categories");
            }
            let encoded = serde_json::to_string(&category).unwrap();
            assert_eq!(
                serde_json::from_str::<NotificationCategory>(&encoded).unwrap(),
                category
            );
        }
        assert_eq!(NotificationCategory::parse("unknown"), None);
        assert_eq!(seen.len(), NotificationKind::ALL.len());

        for kind in NotificationKind::ALL {
            assert!(
                seen.contains(&kind),
                "missing kind {kind:?} from categories"
            );
            assert_eq!(
                NotificationKind::parse(&format!(" {} ", kind.as_str().to_uppercase())),
                Some(kind)
            );
            assert!(!kind.default_title().is_empty());
            assert!(!kind.default_body().is_empty());
            let encoded = serde_json::to_string(&kind).unwrap();
            assert_eq!(
                serde_json::from_str::<NotificationKind>(&encoded).unwrap(),
                kind
            );
        }
        assert_eq!(NotificationKind::parse("nope"), None);

        for sev in [
            NotificationSeverity::Info,
            NotificationSeverity::Success,
            NotificationSeverity::Warning,
            NotificationSeverity::Error,
        ] {
            assert_eq!(
                NotificationSeverity::parse(&format!(" {} ", sev.as_str().to_uppercase())),
                Some(sev)
            );
            let encoded = serde_json::to_string(&sev).unwrap();
            assert_eq!(
                serde_json::from_str::<NotificationSeverity>(&encoded).unwrap(),
                sev
            );
        }
        assert_eq!(NotificationSeverity::parse("fatal"), None);
        assert_eq!(NotificationSeverity::default(), NotificationSeverity::Info);
    }

    #[test]
    fn notification_id_generator_is_unique_and_handles_negative_timestamps() {
        let a = generate_notification_id(1_700_000_000_000);
        let b = generate_notification_id(1_700_000_000_000);
        let c = generate_notification_id(-5);
        assert_ne!(a, b);
        assert!(a < b, "expected {a} < {b}");
        assert!(a.starts_with("notif-"));
        assert!(c.starts_with("notif-0-"));
    }

    #[test]
    fn target_maps_to_pwa_hash_urls_with_precedence_encoding_and_fallbacks() {
        assert_eq!(
            NotificationTarget::Session {
                session_id: "sess 1/a".into(),
                subagent_id: None,
            }
            .to_pwa_hash_url(),
            "/#/session/sess%201%2Fa"
        );
        assert_eq!(
            NotificationTarget::Session {
                session_id: "root-1".into(),
                subagent_id: Some("sub/2".into()),
            }
            .to_pwa_hash_url(),
            "/#/session/root-1/subagent/sub%2F2"
        );
        assert_eq!(
            NotificationTarget::Session {
                session_id: "   ".into(),
                subagent_id: Some("sub-1".into()),
            }
            .to_pwa_hash_url(),
            "/#/"
        );

        assert_eq!(
            NotificationTarget::PullRequest {
                repo_id: "org/repo".into(),
                number: 42,
            }
            .to_pwa_hash_url(),
            "/#/prs/org%2Frepo/42"
        );
        assert_eq!(
            NotificationTarget::PullRequest {
                repo_id: "repo-1".into(),
                number: 0,
            }
            .to_pwa_hash_url(),
            "/#/prs"
        );
        assert_eq!(
            NotificationTarget::PullRequest {
                repo_id: " ".into(),
                number: 7,
            }
            .to_pwa_hash_url(),
            "/#/prs"
        );

        // WorkflowRun precedence: feature_id > session_id > run_id > fallback
        assert_eq!(
            NotificationTarget::WorkflowRun {
                run_id: "wfr-1".into(),
                feature_id: Some("feat/1 2".into()),
                session_id: Some("sess-1".into()),
            }
            .to_pwa_hash_url(),
            "/#/features?feature=feat%2F1%202"
        );
        assert_eq!(
            NotificationTarget::WorkflowRun {
                run_id: "wfr-1".into(),
                feature_id: Some("  ".into()),
                session_id: Some("sess-1".into()),
            }
            .to_pwa_hash_url(),
            "/#/session/sess-1"
        );
        assert_eq!(
            NotificationTarget::WorkflowRun {
                run_id: "wfr/1".into(),
                feature_id: None,
                session_id: None,
            }
            .to_pwa_hash_url(),
            "/#/workflows?tab=runs&run=wfr%2F1"
        );
        assert_eq!(
            NotificationTarget::WorkflowRun {
                run_id: " ".into(),
                feature_id: None,
                session_id: None,
            }
            .to_pwa_hash_url(),
            "/#/workflows?tab=runs"
        );

        // AutomationJob precedence: session_id > job_id > fallback (never emits &run=)
        assert_eq!(
            NotificationTarget::AutomationJob {
                job_id: "job-1".into(),
                run_id: Some("arun-9".into()),
                session_id: Some("sess-auto".into()),
            }
            .to_pwa_hash_url(),
            "/#/session/sess-auto"
        );
        let auto_job_url = NotificationTarget::AutomationJob {
            job_id: "job việt/1".into(),
            run_id: Some("arun-9".into()),
            session_id: None,
        }
        .to_pwa_hash_url();
        assert_eq!(
            auto_job_url,
            "/#/workflows?tab=schedules&job=job%20vi%E1%BB%87t%2F1"
        );
        assert!(!auto_job_url.contains("run="));
        assert_eq!(
            NotificationTarget::AutomationJob {
                job_id: "".into(),
                run_id: Some("arun-9".into()),
                session_id: None,
            }
            .to_pwa_hash_url(),
            "/#/workflows?tab=schedules"
        );

        assert_eq!(
            NotificationTarget::AppUpdate {
                version: "0.7.0-beta.1+mac".into(),
            }
            .to_pwa_hash_url(),
            "/#/settings?tab=updates&version=0.7.0-beta.1%2Bmac"
        );
        assert_eq!(
            NotificationTarget::AppUpdate {
                version: "  ".into(),
            }
            .to_pwa_hash_url(),
            "/#/settings?tab=updates"
        );
    }

    #[test]
    fn target_session_id_and_serde_roundtrip() {
        let targets = [
            (
                NotificationTarget::Session {
                    session_id: " s-1 ".into(),
                    subagent_id: None,
                },
                Some("s-1"),
            ),
            (
                NotificationTarget::PullRequest {
                    repo_id: "r-1".into(),
                    number: 12,
                },
                None,
            ),
            (
                NotificationTarget::WorkflowRun {
                    run_id: "wfr-1".into(),
                    feature_id: None,
                    session_id: Some("s-wf".into()),
                },
                Some("s-wf"),
            ),
            (
                NotificationTarget::AutomationJob {
                    job_id: "job-1".into(),
                    run_id: Some("arun-1".into()),
                    session_id: Some("  ".into()),
                },
                None,
            ),
            (
                NotificationTarget::AppUpdate {
                    version: "0.7.0".into(),
                },
                None,
            ),
        ];

        for (target, expected_sid) in targets {
            assert_eq!(target.session_id(), expected_sid);
            let json = serde_json::to_string(&target).unwrap();
            let decoded: NotificationTarget = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, target);
        }

        let session_json = serde_json::to_value(NotificationTarget::Session {
            session_id: "s-1".into(),
            subagent_id: Some("sub-1".into()),
        })
        .unwrap();
        assert_eq!(session_json["type"], "session");
        assert_eq!(session_json["sessionId"], "s-1");
        assert_eq!(session_json["subagentId"], "sub-1");
    }

    #[test]
    fn new_notification_input_normalizes_record_and_serde_roundtrips() {
        let long_vi = "Đã hoàn thành kiểm tra tính năng thông báo ".repeat(20);
        let input = NewNotificationInput {
            kind: NotificationKind::WorkflowCheckpoint,
            severity: None,
            title: "   ".into(),
            subtitle: Some("   ".into()),
            body: format!("  {long_vi}  "),
            project_name: Some("  agent-desk  ".into()),
            target: Some(NotificationTarget::WorkflowRun {
                run_id: "wfr-7".into(),
                feature_id: None,
                session_id: None,
            }),
            dedupe_key: Some("".into()),
            created_at_ms: Some(0),
        };
        assert_eq!(input.category(), NotificationCategory::Workflow);
        assert_eq!(input.effective_severity(), NotificationSeverity::Warning);

        let input_json = serde_json::to_string(&input).unwrap();
        let decoded_input: NewNotificationInput = serde_json::from_str(&input_json).unwrap();
        assert_eq!(decoded_input.created_at_ms, None);
        assert_eq!(
            decoded_input,
            NewNotificationInput {
                created_at_ms: None,
                ..input.clone()
            }
        );

        let with_epoch = NewNotificationInput {
            created_at_ms: Some(1_700_000_000_123),
            ..input.clone()
        };
        let with_epoch_json = serde_json::to_string(&with_epoch).unwrap();
        assert_eq!(
            serde_json::from_str::<NewNotificationInput>(&with_epoch_json).unwrap(),
            with_epoch
        );

        let record = input.into_record("notif-1".into(), 1_700_000_000_500);
        assert_eq!(record.id, "notif-1");
        assert_eq!(record.category, NotificationCategory::Workflow);
        assert_eq!(record.kind, NotificationKind::WorkflowCheckpoint);
        assert_eq!(record.severity, NotificationSeverity::Warning);
        assert_eq!(record.title, "Workflow checkpoint");
        assert_eq!(record.subtitle, None);
        assert_eq!(record.project_name.as_deref(), Some("agent-desk"));
        assert_eq!(record.dedupe_key, None);
        assert_eq!(record.created_at_ms, 1_700_000_000_500);
        assert!(record.is_unread());
        assert!(!record.is_read());
        assert!(record.body.ends_with('…'));
        assert!(record.body.chars().count() <= MAX_NOTIFICATION_BODY_CHARS);
        assert_eq!(record.pwa_hash_url(), "/#/workflows?tab=runs&run=wfr-7");

        let record_json = serde_json::to_string(&record).unwrap();
        assert_eq!(
            serde_json::from_str::<NotificationRecord>(&record_json).unwrap(),
            record
        );

        let no_target = NewNotificationInput {
            kind: NotificationKind::AppUpdate,
            severity: Some(NotificationSeverity::Success),
            title: "v0.7.0".repeat(60),
            subtitle: Some("Bản cập nhật mới ".repeat(15)),
            body: "Line 1\nLine 2".into(),
            project_name: None,
            target: None,
            dedupe_key: Some("update-0.7.0".into()),
            created_at_ms: Some(1_700_000_000_999),
        }
        .into_record("notif-2".into(), 1_000);
        assert_eq!(no_target.severity, NotificationSeverity::Success);
        assert!(no_target.title.chars().count() <= MAX_NOTIFICATION_TITLE_CHARS);
        assert!(
            no_target
                .subtitle
                .as_ref()
                .is_some_and(|s| s.chars().count() <= MAX_NOTIFICATION_SUBTITLE_CHARS)
        );
        assert_eq!(no_target.body, "Line 1\nLine 2");
        assert_eq!(no_target.created_at_ms, 1_700_000_000_999);
        assert_eq!(no_target.pwa_hash_url(), DEFAULT_PWA_HASH_URL);
    }

    #[test]
    fn list_filter_clamps_limits_and_matches_fields_and_cursor() {
        assert_eq!(
            NotificationListFilter::default().effective_limit(),
            DEFAULT_NOTIFICATION_LIST_LIMIT
        );
        assert_eq!(
            NotificationListFilter {
                limit: Some(0),
                ..Default::default()
            }
            .effective_limit(),
            1
        );
        assert_eq!(
            NotificationListFilter {
                limit: Some(999),
                ..Default::default()
            }
            .effective_limit(),
            MAX_NOTIFICATION_LIST_LIMIT
        );

        let r_unread = NotificationRecord {
            id: "n-10".into(),
            category: NotificationCategory::Git,
            kind: NotificationKind::GitNewPr,
            severity: NotificationSeverity::Info,
            title: "PR #1".into(),
            subtitle: None,
            body: String::new(),
            project_name: None,
            target: None,
            dedupe_key: None,
            created_at_ms: 1_700_000_002_000,
            read_at_ms: None,
        };
        let r_read = NotificationRecord {
            id: "n-20".into(),
            read_at_ms: Some(1_700_000_002_500),
            ..r_unread.clone()
        };

        let filter = NotificationListFilter {
            category: Some(NotificationCategory::Git),
            kind: Some(NotificationKind::GitNewPr),
            unread_only: true,
            limit: Some(25),
            before_created_at_ms: Some(1_700_000_002_000),
            before_id: Some("n-15".into()),
        };
        let filter_json = serde_json::to_string(&filter).unwrap();
        assert_eq!(
            serde_json::from_str::<NotificationListFilter>(&filter_json).unwrap(),
            filter
        );

        assert!(filter.matches(&r_unread));
        assert!(!filter.matches(&r_read));

        let same_ts_higher_id = NotificationRecord {
            id: "n-15".into(),
            ..r_unread.clone()
        };
        assert!(!filter.matches(&same_ts_higher_id));

        let no_before_id = NotificationListFilter {
            before_created_at_ms: Some(1_700_000_002_000),
            before_id: None,
            ..Default::default()
        };
        assert!(!no_before_id.matches(&r_unread));

        let older = NotificationRecord {
            created_at_ms: 1_700_000_001_999,
            ..r_unread
        };
        assert!(no_before_id.matches(&older));
    }
}
