use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};

use crate::models::CoreError;

use super::models::{
    NewNotificationInput, NotificationCategory, NotificationKind, NotificationListFilter,
    NotificationRecord, NotificationSeverity, NotificationTarget, generate_notification_id,
};

/// Maximum number of notification records retained in `state.db`.
pub const MAX_NOTIFICATION_RECORDS: usize = 200;

/// Default TTL dedupe window (in milliseconds) for recurring notification events.
pub const RECURRING_NOTIFICATION_DEDUPE_TTL_MS: i64 = 15_000;

/// KV key inside the `setting` bucket holding serialized [`super::NotificationPreferences`].
pub const NOTIFICATION_PREFERENCES_KEY: &str = "notification_preferences_v1";

const SELECT_COLUMNS: &str = "id, category, kind, severity, title, subtitle, body, project_name, created_at_ms, read_at_ms, dedupe_key, target_json";

/// Deduplication strategy applied when recording a notification with a `dedupe_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationDedupeWindow {
    /// Suppress duplicates permanently as long as a record with the same key exists.
    Exact,
    /// Suppress duplicates within `ttl_ms` milliseconds of the latest matching record.
    TtlMs(i64),
}

/// Resolves the default deduplication window for a notification `kind` and `dedupe_key`.
pub fn default_dedupe_window(kind: NotificationKind, dedupe_key: &str) -> NotificationDedupeWindow {
    let normalized = dedupe_key.trim().to_ascii_lowercase();
    if normalized.starts_with("app-update:")
        || normalized.starts_with("git-pr:")
        || normalized.starts_with("perm:")
        || normalized.starts_with("wf-cp:")
    {
        return NotificationDedupeWindow::Exact;
    }

    match kind {
        NotificationKind::AppUpdate
        | NotificationKind::GitNewPr
        | NotificationKind::SessionPermission
        | NotificationKind::WorkflowCheckpoint => NotificationDedupeWindow::Exact,
        NotificationKind::SessionDone
        | NotificationKind::SessionError
        | NotificationKind::WorkflowStatus
        | NotificationKind::AutomationStatus => {
            NotificationDedupeWindow::TtlMs(RECURRING_NOTIFICATION_DEDUPE_TTL_MS)
        }
    }
}

pub(crate) fn record_notification_conn(
    conn: &Connection,
    input: NewNotificationInput,
    now_ms: i64,
    window_override: Option<NotificationDedupeWindow>,
) -> Result<Option<NotificationRecord>, CoreError> {
    let id_ts = input.created_at_ms.filter(|&ts| ts > 0).unwrap_or(now_ms);
    let record = input.into_record(generate_notification_id(id_ts), now_ms);
    let target_json = record
        .target
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|err| {
            CoreError::Parse(format!("failed to serialize notification target: {err}"))
        })?;

    let tx = conn.unchecked_transaction().map_err(sqlite_err)?;

    if let Some(ref key) = record.dedupe_key {
        let window = window_override.unwrap_or_else(|| default_dedupe_window(record.kind, key));
        let prev_ts: Option<i64> = tx
            .query_row(
                "SELECT created_at_ms FROM notifications
                 WHERE dedupe_key = ?1
                 ORDER BY created_at_ms DESC
                 LIMIT 1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_err)?;

        if let Some(prev_ts) = prev_ts {
            match window {
                NotificationDedupeWindow::Exact => return Ok(None),
                NotificationDedupeWindow::TtlMs(ttl_ms) => {
                    if let Ok(ttl) = u64::try_from(ttl_ms)
                        && ttl > 0
                        && record.created_at_ms.abs_diff(prev_ts) < ttl
                    {
                        return Ok(None);
                    }
                }
            }
        }
    }

    tx.execute(
        "INSERT INTO notifications (
            id, category, kind, severity, title, subtitle, body,
            project_name, created_at_ms, read_at_ms, dedupe_key, target_json
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            &record.id,
            record.category.as_str(),
            record.kind.as_str(),
            record.severity.as_str(),
            &record.title,
            record.subtitle.as_deref(),
            &record.body,
            record.project_name.as_deref(),
            record.created_at_ms,
            record.read_at_ms,
            record.dedupe_key.as_deref(),
            target_json.as_deref(),
        ],
    )
    .map_err(sqlite_err)?;

    let max_records = i64::try_from(MAX_NOTIFICATION_RECORDS).unwrap_or(i64::MAX);
    tx.execute(
        "DELETE FROM notifications
         WHERE id NOT IN (
             SELECT id FROM notifications
             ORDER BY created_at_ms DESC, id DESC
             LIMIT ?1
         )",
        params![max_records],
    )
    .map_err(sqlite_err)?;

    tx.commit().map_err(sqlite_err)?;
    Ok(Some(record))
}

pub(crate) fn list_notifications_conn(
    conn: &Connection,
    filter: &NotificationListFilter,
) -> Result<Vec<NotificationRecord>, CoreError> {
    let mut clauses: Vec<&str> = Vec::new();
    let mut values: Vec<Value> = Vec::new();

    if let Some(category) = filter.category {
        clauses.push("category = ?");
        values.push(Value::Text(category.as_str().to_string()));
    }
    if let Some(kind) = filter.kind {
        clauses.push("kind = ?");
        values.push(Value::Text(kind.as_str().to_string()));
    }
    if filter.unread_only {
        clauses.push("read_at_ms IS NULL");
    }
    if let Some(before_ts) = filter.before_created_at_ms {
        let before_id = filter
            .before_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        if let Some(before_id) = before_id {
            clauses.push("(created_at_ms < ? OR (created_at_ms = ? AND id < ?))");
            values.push(Value::Integer(before_ts));
            values.push(Value::Integer(before_ts));
            values.push(Value::Text(before_id.to_string()));
        } else {
            clauses.push("created_at_ms < ?");
            values.push(Value::Integer(before_ts));
        }
    }

    let mut sql = format!("SELECT {SELECT_COLUMNS} FROM notifications");
    if !clauses.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&clauses.join(" AND "));
    }
    sql.push_str(" ORDER BY created_at_ms DESC, id DESC LIMIT ?");
    let limit = i64::try_from(filter.effective_limit()).unwrap_or(i64::MAX);
    values.push(Value::Integer(limit));

    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let raw_rows = stmt
        .query_map(params_from_iter(values), read_raw_notification_row)
        .map_err(sqlite_err)?;

    let mut records = Vec::new();
    for raw in raw_rows {
        records.push(raw_to_notification_record(raw.map_err(sqlite_err)?)?);
    }
    Ok(records)
}

pub(crate) fn get_notification_conn(
    conn: &Connection,
    id: &str,
) -> Result<Option<NotificationRecord>, CoreError> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let sql = format!("SELECT {SELECT_COLUMNS} FROM notifications WHERE id = ?1");
    let raw = conn
        .query_row(&sql, params![trimmed], read_raw_notification_row)
        .optional()
        .map_err(sqlite_err)?;
    raw.map(raw_to_notification_record).transpose()
}

pub(crate) fn unread_notification_count_conn(conn: &Connection) -> Result<usize, CoreError> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM notifications WHERE read_at_ms IS NULL",
            [],
            |row| row.get(0),
        )
        .map_err(sqlite_err)?;
    Ok(usize::try_from(count.max(0)).unwrap_or(0))
}

pub(crate) fn mark_notification_read_conn(
    conn: &Connection,
    id: &str,
    now_ms: i64,
) -> Result<bool, CoreError> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let affected = conn
        .execute(
            "UPDATE notifications SET read_at_ms = ?1 WHERE id = ?2 AND read_at_ms IS NULL",
            params![now_ms, trimmed],
        )
        .map_err(sqlite_err)?;
    Ok(affected > 0)
}

pub(crate) fn mark_all_notifications_read_conn(
    conn: &Connection,
    now_ms: i64,
) -> Result<usize, CoreError> {
    conn.execute(
        "UPDATE notifications SET read_at_ms = ?1 WHERE read_at_ms IS NULL",
        params![now_ms],
    )
    .map_err(sqlite_err)
}

pub(crate) fn delete_notification_conn(conn: &Connection, id: &str) -> Result<bool, CoreError> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let affected = conn
        .execute("DELETE FROM notifications WHERE id = ?1", params![trimmed])
        .map_err(sqlite_err)?;
    Ok(affected > 0)
}

pub(crate) fn clear_notifications_conn(conn: &Connection) -> Result<usize, CoreError> {
    conn.execute("DELETE FROM notifications", [])
        .map_err(sqlite_err)
}

struct RawNotificationRow {
    id: String,
    category: String,
    kind: String,
    severity: String,
    title: String,
    subtitle: Option<String>,
    body: String,
    project_name: Option<String>,
    created_at_ms: i64,
    read_at_ms: Option<i64>,
    dedupe_key: Option<String>,
    target_json: Option<String>,
}

fn read_raw_notification_row(row: &Row<'_>) -> rusqlite::Result<RawNotificationRow> {
    Ok(RawNotificationRow {
        id: row.get(0)?,
        category: row.get(1)?,
        kind: row.get(2)?,
        severity: row.get(3)?,
        title: row.get(4)?,
        subtitle: row.get(5)?,
        body: row.get(6)?,
        project_name: row.get(7)?,
        created_at_ms: row.get(8)?,
        read_at_ms: row.get(9)?,
        dedupe_key: row.get(10)?,
        target_json: row.get(11)?,
    })
}

fn normalize_non_empty(value: Option<String>) -> Option<String> {
    let trimmed = value?.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn raw_to_notification_record(raw: RawNotificationRow) -> Result<NotificationRecord, CoreError> {
    let kind = NotificationKind::parse(&raw.kind).ok_or_else(|| {
        CoreError::Sqlite(format!(
            "invalid notification kind {:?} for {}",
            raw.kind, raw.id
        ))
    })?;
    let category = NotificationCategory::parse(&raw.category).unwrap_or_else(|| kind.category());
    let severity =
        NotificationSeverity::parse(&raw.severity).unwrap_or_else(|| kind.default_severity());
    let target = match normalize_non_empty(raw.target_json) {
        None => None,
        Some(json) => match serde_json::from_str::<NotificationTarget>(&json) {
            Ok(target) => Some(target),
            Err(err) => {
                eprintln!(
                    "[agent-desk] warning: ignoring corrupt notification target_json for {}: {err}",
                    raw.id
                );
                None
            }
        },
    };

    Ok(NotificationRecord {
        id: raw.id,
        category,
        kind,
        severity,
        title: raw.title,
        subtitle: normalize_non_empty(raw.subtitle),
        body: raw.body,
        project_name: normalize_non_empty(raw.project_name),
        target,
        dedupe_key: normalize_non_empty(raw.dedupe_key),
        created_at_ms: raw.created_at_ms,
        read_at_ms: raw.read_at_ms,
    })
}

fn sqlite_err(err: rusqlite::Error) -> CoreError {
    CoreError::Sqlite(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::{NotificationCategory, NotificationSeverity, NotificationTarget};
    use crate::settings_store::SettingsStore;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-notif-store-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Self { path: dir }
        }

        fn store(&self) -> SettingsStore {
            SettingsStore::open(self.path.join("state.db")).unwrap()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn make_input(
        kind: NotificationKind,
        title: &str,
        dedupe_key: Option<&str>,
    ) -> NewNotificationInput {
        NewNotificationInput {
            kind,
            severity: None,
            title: title.to_string(),
            subtitle: None,
            body: format!("body for {title}"),
            project_name: Some("agent-desk".to_string()),
            target: None,
            dedupe_key: dedupe_key.map(str::to_string),
            created_at_ms: None,
        }
    }

    #[test]
    fn default_dedupe_window_classifies_one_shot_keys_and_recurring_kinds() {
        for (kind, key) in [
            (NotificationKind::AppUpdate, "app-update:0.7.0"),
            (NotificationKind::GitNewPr, "git-pr:repo-1:42"),
            (NotificationKind::SessionPermission, "perm:p-1"),
            (NotificationKind::WorkflowCheckpoint, "wf-cp:run-1:step-1"),
            (NotificationKind::SessionDone, "  APP-UPDATE:0.8.0  "),
            (NotificationKind::SessionError, "Git-Pr:org/repo:7"),
            (NotificationKind::WorkflowStatus, "PERM:perm-99"),
            (NotificationKind::AutomationStatus, "WF-CP:wfr-2:cp-3"),
            (NotificationKind::AppUpdate, "custom-update-key"),
            (NotificationKind::GitNewPr, "custom-pr-key"),
            (NotificationKind::SessionPermission, "custom-perm-key"),
            (NotificationKind::WorkflowCheckpoint, "custom-cp-key"),
        ] {
            assert_eq!(
                default_dedupe_window(kind, key),
                NotificationDedupeWindow::Exact,
                "expected Exact for ({kind:?}, {key:?})"
            );
        }

        for (kind, key) in [
            (NotificationKind::SessionDone, "session-done:s-1"),
            (NotificationKind::SessionError, "session-error:s-1"),
            (NotificationKind::WorkflowStatus, "wf-done:run-1"),
            (NotificationKind::AutomationStatus, "auto:job-1:run-1"),
        ] {
            assert_eq!(
                default_dedupe_window(kind, key),
                NotificationDedupeWindow::TtlMs(RECURRING_NOTIFICATION_DEDUPE_TTL_MS),
                "expected TTL for ({kind:?}, {key:?})"
            );
        }
    }

    #[test]
    fn record_and_get_notification_roundtrips_all_fields_including_target_and_project_name() {
        let dir = TempDir::new("roundtrip");
        let store = dir.store();
        let base_ts = 1_700_000_000_000;

        let targets = [
            NotificationTarget::Session {
                session_id: "sess-1".into(),
                subagent_id: Some("sub-2".into()),
            },
            NotificationTarget::PullRequest {
                repo_id: "repo-1".into(),
                number: 42,
            },
            NotificationTarget::WorkflowRun {
                run_id: "wfr-1".into(),
                feature_id: Some("feat-1".into()),
                session_id: Some("sess-wf".into()),
            },
            NotificationTarget::AutomationJob {
                job_id: "job-1".into(),
                run_id: Some("arun-1".into()),
                session_id: None,
            },
            NotificationTarget::AppUpdate {
                version: "0.7.0".into(),
            },
        ];

        for (idx, target) in targets.into_iter().enumerate() {
            let ts = base_ts + idx as i64;
            let input = NewNotificationInput {
                kind: NotificationKind::WorkflowStatus,
                severity: Some(NotificationSeverity::Warning),
                title: format!("Title {idx}"),
                subtitle: Some(format!("Sub {idx}")),
                body: format!("Body {idx}"),
                project_name: Some("agent-desk".into()),
                target: Some(target.clone()),
                dedupe_key: Some(format!("rt-key-{idx}")),
                created_at_ms: Some(ts),
            };
            let inserted = store.record_notification(input, ts + 500).unwrap().unwrap();
            let fetched = store.get_notification(&inserted.id).unwrap().unwrap();
            assert_eq!(fetched, inserted);
            assert_eq!(fetched.target, Some(target));
            assert_eq!(
                fetched.subtitle.as_deref(),
                Some(format!("Sub {idx}")).as_deref()
            );
            assert_eq!(fetched.project_name.as_deref(), Some("agent-desk"));
            assert_eq!(
                fetched.dedupe_key.as_deref(),
                Some(format!("rt-key-{idx}")).as_deref()
            );
            assert_eq!(fetched.created_at_ms, ts);
            assert_eq!(fetched.read_at_ms, None);
        }

        assert_eq!(store.get_notification("").unwrap(), None);
        assert_eq!(store.get_notification("   ").unwrap(), None);
        assert_eq!(store.get_notification("missing-id").unwrap(), None);

        // Corrupt target_json recovers cleanly to target: None.
        let conn = Connection::open(store.db_path()).unwrap();
        conn.execute(
            "INSERT INTO notifications (
                id, category, kind, severity, title, subtitle, body,
                project_name, created_at_ms, read_at_ms, dedupe_key, target_json
            ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, NULL, ?7, NULL, NULL, ?8)",
            rusqlite::params![
                "notif-corrupt-target",
                "git",
                "git_new_pr",
                "info",
                "Corrupt target",
                "body",
                base_ts + 999,
                "{not-valid-json"
            ],
        )
        .unwrap();
        drop(conn);

        let recovered = store
            .get_notification("notif-corrupt-target")
            .unwrap()
            .unwrap();
        assert_eq!(recovered.target, None);
        assert_eq!(recovered.category, NotificationCategory::Git);
        assert_eq!(recovered.kind, NotificationKind::GitNewPr);
    }

    #[test]
    fn record_notification_enforces_200_cap_pruning_newest_first_and_same_ms_burst() {
        let dir_inc = TempDir::new("cap-inc");
        let store_inc = dir_inc.store();
        let base_ts = 1_700_000_000_000;

        for i in 0..215_i64 {
            let input = make_input(NotificationKind::SessionDone, &format!("msg-{i}"), None);
            let inserted = store_inc.record_notification(input, base_ts + i).unwrap();
            assert!(inserted.is_some());
        }

        assert_eq!(
            store_inc.unread_notification_count().unwrap(),
            MAX_NOTIFICATION_RECORDS
        );
        let listed = store_inc
            .list_notifications(&NotificationListFilter {
                limit: Some(MAX_NOTIFICATION_RECORDS),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(listed.len(), MAX_NOTIFICATION_RECORDS);
        assert_eq!(listed.first().unwrap().title, "msg-214");
        assert_eq!(listed.last().unwrap().title, "msg-15");
        assert!(
            listed
                .windows(2)
                .all(|w| w[0].created_at_ms > w[1].created_at_ms)
        );

        // Same-millisecond burst must also retain strictly the 200 newest entries.
        let dir_burst = TempDir::new("cap-burst");
        let store_burst = dir_burst.store();
        let same_ts = 1_700_000_100_000;
        for i in 0..205_usize {
            let input = make_input(NotificationKind::SessionDone, &format!("burst-{i}"), None);
            let inserted = store_burst.record_notification(input, same_ts).unwrap();
            assert!(inserted.is_some());
        }

        assert_eq!(
            store_burst.unread_notification_count().unwrap(),
            MAX_NOTIFICATION_RECORDS
        );
        let burst_listed = store_burst
            .list_notifications(&NotificationListFilter {
                limit: Some(MAX_NOTIFICATION_RECORDS),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(burst_listed.len(), MAX_NOTIFICATION_RECORDS);
        assert_eq!(burst_listed.first().unwrap().title, "burst-204");
        assert_eq!(burst_listed.last().unwrap().title, "burst-5");
    }

    #[test]
    fn record_notification_exact_dedupe_suppresses_one_shot_keys_even_after_read() {
        let dir = TempDir::new("exact-dedupe");
        let store = dir.store();
        let base_ts = 1_700_000_000_000;

        let cases = [
            (
                NotificationKind::AppUpdate,
                "app-update:0.7.0",
                "app-update:0.8.0",
            ),
            (
                NotificationKind::GitNewPr,
                "git-pr:repo-1:42",
                "git-pr:repo-1:43",
            ),
            (
                NotificationKind::SessionPermission,
                "perm:perm-1",
                "perm:perm-2",
            ),
            (
                NotificationKind::WorkflowCheckpoint,
                "wf-cp:run-1:step-2",
                "wf-cp:run-1:step-3",
            ),
        ];

        let mut expected_unread = 0_usize;
        for (kind, key, other_key) in cases {
            let first = store
                .record_notification(make_input(kind, "first", Some(key)), base_ts)
                .unwrap()
                .unwrap();
            expected_unread += 1;
            assert_eq!(store.unread_notification_count().unwrap(), expected_unread);

            // Duplicate with whitespace hours later is suppressed.
            let dup = store
                .record_notification(
                    make_input(kind, "dup", Some(&format!("  {key}  "))),
                    base_ts + 86_400_000,
                )
                .unwrap();
            assert_eq!(dup, None);
            assert_eq!(store.unread_notification_count().unwrap(), expected_unread);

            // Even after marking read, exact dedupe continues to suppress duplicates.
            assert!(
                store
                    .mark_notification_read(&first.id, base_ts + 100)
                    .unwrap()
            );
            expected_unread -= 1;
            let dup_after_read = store
                .record_notification(
                    make_input(kind, "dup-after-read", Some(key)),
                    base_ts + 172_800_000,
                )
                .unwrap();
            assert_eq!(dup_after_read, None);
            assert_eq!(store.unread_notification_count().unwrap(), expected_unread);

            // Different key inserts cleanly.
            let distinct = store
                .record_notification(make_input(kind, "distinct", Some(other_key)), base_ts + 200)
                .unwrap();
            assert!(distinct.is_some());
            expected_unread += 1;
            assert_eq!(store.unread_notification_count().unwrap(), expected_unread);
        }

        // Blank or missing dedupe keys are never suppressed.
        assert!(
            store
                .record_notification(
                    make_input(NotificationKind::AppUpdate, "no-key-1", Some("   ")),
                    base_ts + 300
                )
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .record_notification(
                    make_input(NotificationKind::AppUpdate, "no-key-2", None),
                    base_ts + 301
                )
                .unwrap()
                .is_some()
        );
        assert_eq!(
            store.unread_notification_count().unwrap(),
            expected_unread + 2
        );
    }

    #[test]
    fn record_notification_ttl_dedupe_suppresses_within_window_and_allows_after_expiry() {
        let dir = TempDir::new("ttl-dedupe");
        let store = dir.store();
        let base_ts = 1_700_000_000_000;

        for (kind, key) in [
            (NotificationKind::SessionDone, "session-done:s-1"),
            (NotificationKind::SessionError, "session-error:s-1"),
        ] {
            let unread_before = store.unread_notification_count().unwrap();
            let first = store
                .record_notification(make_input(kind, "t0", Some(key)), base_ts)
                .unwrap();
            assert!(first.is_some());
            assert_eq!(
                store.unread_notification_count().unwrap(),
                unread_before + 1
            );

            for delta in [0_i64, 14_999, -1_000] {
                let dup = store
                    .record_notification(make_input(kind, "dup", Some(key)), base_ts + delta)
                    .unwrap();
                assert_eq!(dup, None, "expected suppression for {key} at delta {delta}");
                assert_eq!(
                    store.unread_notification_count().unwrap(),
                    unread_before + 1
                );
            }

            let after_ttl = store
                .record_notification(
                    make_input(kind, "after-ttl", Some(key)),
                    base_ts + RECURRING_NOTIFICATION_DEDUPE_TTL_MS,
                )
                .unwrap();
            assert!(after_ttl.is_some());
            assert_eq!(
                store.unread_notification_count().unwrap(),
                unread_before + 2
            );
        }

        // Custom TTL override via record_notification_with_dedupe.
        let custom_key = "custom:ttl:1";
        assert!(
            store
                .record_notification_with_dedupe(
                    make_input(NotificationKind::WorkflowStatus, "c1", Some(custom_key)),
                    base_ts,
                    NotificationDedupeWindow::TtlMs(5_000),
                )
                .unwrap()
                .is_some()
        );
        assert_eq!(
            store
                .record_notification_with_dedupe(
                    make_input(NotificationKind::WorkflowStatus, "c2", Some(custom_key)),
                    base_ts + 4_999,
                    NotificationDedupeWindow::TtlMs(5_000),
                )
                .unwrap(),
            None
        );
        assert!(
            store
                .record_notification_with_dedupe(
                    make_input(NotificationKind::WorkflowStatus, "c3", Some(custom_key)),
                    base_ts + 5_000,
                    NotificationDedupeWindow::TtlMs(5_000),
                )
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn list_notifications_filters_by_unread_category_kind_limit_and_cursor() {
        let dir = TempDir::new("list-filters");
        let store = dir.store();
        let base_ts = 1_700_000_000_000;

        let mut all = [
            store
                .record_notification(
                    make_input(NotificationKind::SessionDone, "s-done", None),
                    base_ts + 10,
                )
                .unwrap()
                .unwrap(),
            store
                .record_notification(
                    make_input(NotificationKind::SessionError, "s-err", None),
                    base_ts + 20,
                )
                .unwrap()
                .unwrap(),
            store
                .record_notification(
                    make_input(NotificationKind::GitNewPr, "git-1", None),
                    base_ts + 20,
                )
                .unwrap()
                .unwrap(),
            store
                .record_notification(
                    make_input(NotificationKind::WorkflowCheckpoint, "wf-cp", None),
                    base_ts + 30,
                )
                .unwrap()
                .unwrap(),
            store
                .record_notification(
                    make_input(NotificationKind::AppUpdate, "upd-1", None),
                    base_ts + 40,
                )
                .unwrap()
                .unwrap(),
        ];

        assert!(
            store
                .mark_notification_read(&all[1].id, base_ts + 100)
                .unwrap()
        );
        all[1].read_at_ms = Some(base_ts + 100);
        all.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| b.id.cmp(&a.id))
        });

        let filters = [
            NotificationListFilter::default(),
            NotificationListFilter {
                unread_only: true,
                ..Default::default()
            },
            NotificationListFilter {
                category: Some(NotificationCategory::Session),
                ..Default::default()
            },
            NotificationListFilter {
                category: Some(NotificationCategory::Session),
                unread_only: true,
                ..Default::default()
            },
            NotificationListFilter {
                kind: Some(NotificationKind::GitNewPr),
                ..Default::default()
            },
            NotificationListFilter {
                limit: Some(0),
                ..Default::default()
            },
            NotificationListFilter {
                limit: Some(2),
                ..Default::default()
            },
            NotificationListFilter {
                before_created_at_ms: Some(base_ts + 20),
                before_id: Some(all[2].id.clone()),
                ..Default::default()
            },
            NotificationListFilter {
                before_created_at_ms: Some(base_ts + 20),
                before_id: None,
                ..Default::default()
            },
        ];

        for filter in filters {
            let expected: Vec<NotificationRecord> = all
                .iter()
                .filter(|r| filter.matches(r))
                .take(filter.effective_limit())
                .cloned()
                .collect();
            let actual = store.list_notifications(&filter).unwrap();
            assert_eq!(actual, expected, "mismatch for filter {filter:?}");
        }
    }

    #[test]
    fn read_delete_and_clear_operations_update_state_and_unread_count() {
        let dir = TempDir::new("read-delete-clear");
        let store = dir.store();
        let base_ts = 1_700_000_000_000;

        let r1 = store
            .record_notification(
                make_input(NotificationKind::SessionDone, "r1", None),
                base_ts + 1,
            )
            .unwrap()
            .unwrap();
        let r2 = store
            .record_notification(
                make_input(NotificationKind::GitNewPr, "r2", None),
                base_ts + 2,
            )
            .unwrap()
            .unwrap();
        let r3 = store
            .record_notification(
                make_input(NotificationKind::AppUpdate, "r3", None),
                base_ts + 3,
            )
            .unwrap()
            .unwrap();
        assert_eq!(store.unread_notification_count().unwrap(), 3);

        // mark_notification_read transitions unread -> read and preserves first read_at_ms.
        assert!(store.mark_notification_read(&r1.id, base_ts + 100).unwrap());
        assert_eq!(store.unread_notification_count().unwrap(), 2);
        assert_eq!(
            store.get_notification(&r1.id).unwrap().unwrap().read_at_ms,
            Some(base_ts + 100)
        );
        assert!(!store.mark_notification_read(&r1.id, base_ts + 200).unwrap());
        assert_eq!(
            store.get_notification(&r1.id).unwrap().unwrap().read_at_ms,
            Some(base_ts + 100)
        );
        assert!(
            !store
                .mark_notification_read("unknown", base_ts + 200)
                .unwrap()
        );
        assert!(!store.mark_notification_read("  ", base_ts + 200).unwrap());

        // mark_all_notifications_read marks remaining unread and keeps earlier read_at_ms.
        assert_eq!(store.mark_all_notifications_read(base_ts + 300).unwrap(), 2);
        assert_eq!(store.unread_notification_count().unwrap(), 0);
        assert_eq!(
            store.get_notification(&r1.id).unwrap().unwrap().read_at_ms,
            Some(base_ts + 100)
        );
        assert_eq!(
            store.get_notification(&r2.id).unwrap().unwrap().read_at_ms,
            Some(base_ts + 300)
        );
        assert_eq!(
            store.get_notification(&r3.id).unwrap().unwrap().read_at_ms,
            Some(base_ts + 300)
        );
        assert_eq!(store.mark_all_notifications_read(base_ts + 400).unwrap(), 0);

        // Record an unread notification and verify deleting read vs unread items.
        let r4 = store
            .record_notification(
                make_input(NotificationKind::SessionError, "r4", None),
                base_ts + 4,
            )
            .unwrap()
            .unwrap();
        assert_eq!(store.unread_notification_count().unwrap(), 1);
        assert!(store.delete_notification(&r1.id).unwrap());
        assert_eq!(store.unread_notification_count().unwrap(), 1);
        assert!(store.delete_notification(&r4.id).unwrap());
        assert_eq!(store.unread_notification_count().unwrap(), 0);
        assert!(!store.delete_notification(&r4.id).unwrap());
        assert!(!store.delete_notification("").unwrap());

        // Clear removes remaining notifications and returns count.
        assert_eq!(store.clear_notifications().unwrap(), 2);
        assert_eq!(store.clear_notifications().unwrap(), 0);
        assert_eq!(store.unread_notification_count().unwrap(), 0);
        assert!(
            store
                .list_notifications(&NotificationListFilter::default())
                .unwrap()
                .is_empty()
        );
    }
}
