use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::automation::models::{
    AutomationJob, AutomationRun, AutomationRunStatus, MAX_STORED_AUTOMATION_RUNS,
};
use crate::hub_reader::read_hub_automation_data;
use crate::models::CoreError;
use crate::settings_store::{SettingsStore, SettingsTx};
use crate::workspace::WorkspacePaths;

use super::AutomationError;

pub const BUCKET_AUTOMATION_JOB: &str = "automation_job";
pub const BUCKET_AUTOMATION_RUN: &str = "automation_run";
pub const BUCKET_DELETED_AUTOMATION_JOB: &str = "deleted_automation_job";
pub const BUCKET_DELETED_AUTOMATION_RUN: &str = "deleted_automation_run";

const INTERRUPTED_LEGACY_HUB_MESSAGE: &str = "Interrupted in legacy hub.db";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeletedAutomationRecord {
    deleted_at: i64,
}

enum StateOverlayLookup<T> {
    Deleted,
    Found(Box<T>),
    CheckHub,
}

/// Lists all effective automation jobs by overlaying writable `state.db` entries and tombstones
/// on top of read-only `hub.db`, coerce-safing legacy hub jobs in memory only.
pub fn list_automation_jobs(
    paths: &WorkspacePaths,
    store: &SettingsStore,
) -> Result<Vec<AutomationJob>, AutomationError> {
    let (hub_jobs, _) = read_hub_automation_data(&paths.hub_db)?;
    let hub_jobs: HashMap<String, AutomationJob> = hub_jobs
        .into_iter()
        .map(|(id, job)| (id, coerce_hub_job(job)))
        .collect();
    let merged = merge_state_overlay(
        store,
        hub_jobs,
        BUCKET_AUTOMATION_JOB,
        BUCKET_DELETED_AUTOMATION_JOB,
        |job| &mut job.id,
    )?;

    let mut jobs: Vec<AutomationJob> = merged.into_values().collect();
    jobs.sort_by(compare_automation_jobs);
    Ok(jobs)
}

/// Fetches a single automation job by ID from the `state.db` + `hub.db` overlay.
pub fn get_automation_job(
    paths: &WorkspacePaths,
    store: &SettingsStore,
    id: &str,
) -> Result<Option<AutomationJob>, AutomationError> {
    get_overlay_record(
        store,
        BUCKET_AUTOMATION_JOB,
        BUCKET_DELETED_AUTOMATION_JOB,
        id,
        |job: &mut AutomationJob| &mut job.id,
        || {
            let (hub_jobs, _) = read_hub_automation_data(&paths.hub_db)?;
            Ok(hub_jobs
                .into_iter()
                .map(|(job_id, job)| (job_id, coerce_hub_job(job)))
                .collect())
        },
    )
}

/// Persists or updates an automation job in `state.db`, always clearing `imported_from_hub`
/// and any prior tombstone for its ID in the same transaction.
pub fn upsert_automation_job(
    store: &SettingsStore,
    job: &AutomationJob,
) -> Result<(), AutomationError> {
    let job_id = job.id.trim();
    if job_id.is_empty() {
        return Err(AutomationError::InvalidInput {
            code: "invalid_job_id",
            message: "Automation job id is required".to_string(),
        });
    }
    let mut normalized = job.clone();
    normalized.id = job_id.to_string();
    normalized.imported_from_hub = false;
    let payload = serialize_json(&normalized, BUCKET_AUTOMATION_JOB)?;
    store.with_transaction(|tx| {
        tx.delete_kv(BUCKET_DELETED_AUTOMATION_JOB, job_id)?;
        tx.set_kv(BUCKET_AUTOMATION_JOB, job_id, &payload)?;
        Ok(())
    })?;
    Ok(())
}

/// Deletes an automation job and its runs atomically in `state.db`, recording tombstones so
/// `hub.db` copies stay hidden without ever modifying `hub.db`. Returns whether anything was
/// deleted.
pub fn delete_automation_job(
    paths: &WorkspacePaths,
    store: &SettingsStore,
    id: &str,
    now_ms: i64,
) -> Result<bool, AutomationError> {
    let job_id = id.trim();
    if job_id.is_empty() {
        return Ok(false);
    }

    let (hub_jobs, hub_runs) = read_hub_automation_data(&paths.hub_db)?;
    let job_tombstone = serialize_json(
        &DeletedAutomationRecord { deleted_at: now_ms },
        BUCKET_DELETED_AUTOMATION_JOB,
    )?;
    let run_tombstone = serialize_json(
        &DeletedAutomationRecord { deleted_at: now_ms },
        BUCKET_DELETED_AUTOMATION_RUN,
    )?;
    let hub_run_ids: Vec<String> = hub_runs
        .into_iter()
        .filter(|(_, run)| run.job_id.trim() == job_id)
        .map(|(run_id, _)| run_id)
        .collect();

    let deleted = store.with_transaction(|tx| {
        if tx.get_kv(BUCKET_DELETED_AUTOMATION_JOB, job_id)?.is_some() {
            return Ok(false);
        }
        let exists_in_state = tx.get_kv(BUCKET_AUTOMATION_JOB, job_id)?.is_some();
        let exists_in_hub = hub_jobs.contains_key(job_id);
        if !exists_in_state && !exists_in_hub {
            return Ok(false);
        }

        tx.delete_kv(BUCKET_AUTOMATION_JOB, job_id)?;
        tx.set_kv(BUCKET_DELETED_AUTOMATION_JOB, job_id, &job_tombstone)?;

        let mut state_run_ids = Vec::new();
        for (raw_run_id, payload) in tx.list_bucket(BUCKET_AUTOMATION_RUN)? {
            let Ok(run) = serde_json::from_str::<AutomationRun>(&payload) else {
                continue;
            };
            if run.job_id.trim() == job_id {
                state_run_ids.push(raw_run_id);
            }
        }
        for run_id in &state_run_ids {
            tx.delete_kv(BUCKET_AUTOMATION_RUN, run_id)?;
        }
        for run_id in &hub_run_ids {
            tx.set_kv(BUCKET_DELETED_AUTOMATION_RUN, run_id, &run_tombstone)?;
        }
        Ok(true)
    })?;
    Ok(deleted)
}

/// Lists effective automation runs ordered newest-first, excluding runs of tombstoned jobs and
/// tombstoned run IDs.
pub fn list_automation_runs(
    paths: &WorkspacePaths,
    store: &SettingsStore,
    job_id: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<AutomationRun>, AutomationError> {
    let (_, hub_runs) = read_hub_automation_data(&paths.hub_db)?;
    let merged = store.with_transaction(|tx| {
        let mut map: HashMap<String, AutomationRun> = hub_runs
            .into_iter()
            .map(|(id, run)| (id, coerce_hub_run(run)))
            .collect();
        for (raw_id, payload) in tx.list_bucket(BUCKET_AUTOMATION_RUN)? {
            let Ok(mut run) = serde_json::from_str::<AutomationRun>(&payload) else {
                continue;
            };
            let id = resolve_record_id(&run.id, &raw_id);
            if id.is_empty() {
                continue;
            }
            run.id = id.clone();
            map.insert(id, run);
        }
        for id in read_tombstone_ids_tx(tx, BUCKET_DELETED_AUTOMATION_RUN)? {
            map.remove(&id);
        }
        let tombstoned_jobs = read_tombstone_ids_tx(tx, BUCKET_DELETED_AUTOMATION_JOB)?;
        if !tombstoned_jobs.is_empty() {
            map.retain(|_, run| !tombstoned_jobs.contains(run.job_id.trim()));
        }
        Ok(map)
    })?;

    let job_filter = job_id.map(str::trim).filter(|id| !id.is_empty());
    let mut runs: Vec<AutomationRun> = merged
        .into_values()
        .filter(|run| match job_filter {
            Some(job_id) => run.job_id.trim() == job_id,
            None => true,
        })
        .collect();
    runs.sort_by(compare_automation_runs);
    if let Some(limit) = limit {
        runs.truncate(limit);
    }
    Ok(runs)
}

/// Lists automation runs stored only in `state.db` (without reading `hub.db`), ordered
/// newest-first. Used by startup reconciliation to fail stuck `Dispatching` runs.
pub fn list_state_automation_runs(
    store: &SettingsStore,
) -> Result<Vec<AutomationRun>, AutomationError> {
    let mut runs = store.with_transaction(|tx| {
        let tombstoned_runs = read_tombstone_ids_tx(tx, BUCKET_DELETED_AUTOMATION_RUN)?;
        let tombstoned_jobs = read_tombstone_ids_tx(tx, BUCKET_DELETED_AUTOMATION_JOB)?;
        let mut out = Vec::new();
        for (raw_id, payload) in tx.list_bucket(BUCKET_AUTOMATION_RUN)? {
            let Ok(mut run) = serde_json::from_str::<AutomationRun>(&payload) else {
                continue;
            };
            let id = resolve_record_id(&run.id, &raw_id);
            if id.is_empty() || tombstoned_runs.contains(&id) {
                continue;
            }
            run.id = id;
            if !tombstoned_jobs.is_empty() && tombstoned_jobs.contains(run.job_id.trim()) {
                continue;
            }
            out.push(run);
        }
        Ok(out)
    })?;
    runs.sort_by(compare_automation_runs);
    Ok(runs)
}

/// Fetches a single automation run by ID from the `state.db` + `hub.db` overlay.
pub fn get_automation_run(
    paths: &WorkspacePaths,
    store: &SettingsStore,
    id: &str,
) -> Result<Option<AutomationRun>, AutomationError> {
    let run = get_overlay_record(
        store,
        BUCKET_AUTOMATION_RUN,
        BUCKET_DELETED_AUTOMATION_RUN,
        id,
        |run: &mut AutomationRun| &mut run.id,
        || {
            let (_, hub_runs) = read_hub_automation_data(&paths.hub_db)?;
            Ok(hub_runs
                .into_iter()
                .map(|(run_id, run)| (run_id, coerce_hub_run(run)))
                .collect())
        },
    )?;
    let Some(run) = run else {
        return Ok(None);
    };
    let job_id = run.job_id.trim();
    if !job_id.is_empty()
        && store
            .get_kv(BUCKET_DELETED_AUTOMATION_JOB, job_id)?
            .is_some()
    {
        return Ok(None);
    }
    Ok(Some(run))
}

/// Persists or updates an automation run in `state.db` in one transaction, clearing any prior
/// run tombstone and pruning oldest terminal runs beyond [`MAX_STORED_AUTOMATION_RUNS`] while
/// exempting `Dispatching` runs.
pub fn upsert_automation_run(
    store: &SettingsStore,
    run: &AutomationRun,
) -> Result<(), AutomationError> {
    let run_id = run.id.trim();
    if run_id.is_empty() {
        return Err(AutomationError::InvalidInput {
            code: "invalid_run_id",
            message: "Automation run id is required".to_string(),
        });
    }
    let mut normalized = run.clone();
    normalized.id = run_id.to_string();
    let payload = serialize_json(&normalized, BUCKET_AUTOMATION_RUN)?;

    store.with_transaction(|tx| {
        tx.delete_kv(BUCKET_DELETED_AUTOMATION_RUN, run_id)?;
        tx.set_kv(BUCKET_AUTOMATION_RUN, run_id, &payload)?;

        let stored = tx.list_bucket(BUCKET_AUTOMATION_RUN)?;
        let excess = stored.len().saturating_sub(MAX_STORED_AUTOMATION_RUNS);
        if excess > 0 {
            let mut candidates: Vec<(i64, String, String)> = Vec::new();
            for (raw_id, raw_payload) in &stored {
                let Ok(parsed) = serde_json::from_str::<AutomationRun>(raw_payload) else {
                    continue;
                };
                if parsed.status == AutomationRunStatus::Dispatching {
                    continue;
                }
                let sort_id = resolve_record_id(&parsed.id, raw_id);
                candidates.push((parsed.started_at_ms, sort_id, raw_id.clone()));
            }
            candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            let prune_count = excess.min(candidates.len());
            for (_, _, raw_id) in candidates.into_iter().take(prune_count) {
                tx.delete_kv(BUCKET_AUTOMATION_RUN, &raw_id)?;
            }
        }
        Ok(())
    })?;
    Ok(())
}

fn coerce_hub_job(mut job: AutomationJob) -> AutomationJob {
    job.enabled = false;
    job.next_run_at_ms = None;
    job.imported_from_hub = true;
    if job.last_run_status == Some(AutomationRunStatus::Dispatching) {
        job.last_run_status = Some(AutomationRunStatus::Failed);
        if job.last_run_message.trim().is_empty() {
            job.last_run_message = INTERRUPTED_LEGACY_HUB_MESSAGE.to_string();
        }
    }
    job
}

fn coerce_hub_run(mut run: AutomationRun) -> AutomationRun {
    if run.status == AutomationRunStatus::Dispatching {
        run.status = AutomationRunStatus::Failed;
        run.message = INTERRUPTED_LEGACY_HUB_MESSAGE.to_string();
    }
    run
}

fn compare_automation_jobs(a: &AutomationJob, b: &AutomationJob) -> Ordering {
    match (a.enabled, b.enabled) {
        (true, true) => match (a.next_run_at_ms, b.next_run_at_ms) {
            (Some(na), Some(nb)) => na.cmp(&nb).then_with(|| a.id.cmp(&b.id)),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => a.id.cmp(&b.id),
        },
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => b
            .updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.id.cmp(&b.id)),
    }
}

fn compare_automation_runs(a: &AutomationRun, b: &AutomationRun) -> Ordering {
    b.started_at_ms
        .cmp(&a.started_at_ms)
        .then_with(|| b.id.cmp(&a.id))
}

fn merge_state_overlay<T, F>(
    store: &SettingsStore,
    hub_map: HashMap<String, T>,
    item_bucket: &str,
    deleted_bucket: &str,
    id_field: F,
) -> Result<HashMap<String, T>, AutomationError>
where
    T: DeserializeOwned,
    F: Fn(&mut T) -> &mut String,
{
    let merged = store.with_transaction(|tx| {
        let mut map = hub_map;
        for (raw_id, payload) in tx.list_bucket(item_bucket)? {
            let Ok(mut item) = serde_json::from_str::<T>(&payload) else {
                continue;
            };
            let id = resolve_record_id(id_field(&mut item), &raw_id);
            if id.is_empty() {
                continue;
            }
            *id_field(&mut item) = id.clone();
            map.insert(id, item);
        }
        for id in read_tombstone_ids_tx(tx, deleted_bucket)? {
            map.remove(&id);
        }
        Ok(map)
    })?;
    Ok(merged)
}

fn get_overlay_record<T, F, H>(
    store: &SettingsStore,
    item_bucket: &str,
    deleted_bucket: &str,
    raw_id: &str,
    id_field: F,
    load_hub: H,
) -> Result<Option<T>, AutomationError>
where
    T: DeserializeOwned,
    F: Fn(&mut T) -> &mut String,
    H: FnOnce() -> Result<HashMap<String, T>, CoreError>,
{
    let id = raw_id.trim();
    if id.is_empty() {
        return Ok(None);
    }

    let lookup = store.with_transaction(|tx| {
        if tx.get_kv(deleted_bucket, id)?.is_some() {
            return Ok(StateOverlayLookup::Deleted);
        }
        if let Some(payload) = tx.get_kv(item_bucket, id)? {
            if let Ok(mut item) = serde_json::from_str::<T>(&payload) {
                *id_field(&mut item) = id.to_string();
                return Ok(StateOverlayLookup::Found(Box::new(item)));
            }
            return Ok(StateOverlayLookup::Deleted);
        }
        Ok(StateOverlayLookup::CheckHub)
    })?;

    match lookup {
        StateOverlayLookup::Deleted => Ok(None),
        StateOverlayLookup::Found(item) => Ok(Some(*item)),
        StateOverlayLookup::CheckHub => Ok(load_hub()?.remove(id)),
    }
}

fn read_tombstone_ids_tx(tx: &SettingsTx<'_>, bucket: &str) -> Result<HashSet<String>, CoreError> {
    let mut ids = HashSet::new();
    for (raw_id, _) in tx.list_bucket(bucket)? {
        let trimmed = raw_id.trim();
        if !trimmed.is_empty() {
            ids.insert(trimmed.to_string());
        }
    }
    Ok(ids)
}

fn resolve_record_id(struct_id: &str, raw_id: &str) -> String {
    let trimmed = struct_id.trim();
    if trimmed.is_empty() {
        raw_id.trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn serialize_json<T: Serialize>(value: &T, bucket: &str) -> Result<String, AutomationError> {
    serde_json::to_string(value).map_err(|err| {
        AutomationError::Storage(CoreError::Parse(format!(
            "failed to serialize {bucket} payload: {err}"
        )))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::models::{
        AutomationAction, AutomationActionKind, AutomationSchedule, AutomationTriggerKind,
        AutomationTriggerSource,
    };
    use crate::settings_store::SettingsStore;
    use crate::workspace::WorkspacePaths;
    use rusqlite::{Connection, params};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const BASE_TS: i64 = 1_796_800_000_000;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempEnv {
        dir: PathBuf,
        paths: WorkspacePaths,
        store: SettingsStore,
    }

    impl TempEnv {
        fn new(label: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-aut-store-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let hub_db = dir.join("hub.db");
            let state_db = dir.join("state.db");
            let conn = Connection::open(&hub_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE kv_records (
                    bucket TEXT NOT NULL,
                    id TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    updated_at TEXT NOT NULL DEFAULT '',
                    PRIMARY KEY (bucket, id)
                );",
            )
            .unwrap();
            drop(conn);
            let store = SettingsStore::open(state_db).unwrap();
            let paths = WorkspacePaths {
                hub_db,
                antigravity_summaries_db: dir.join("summaries.db"),
                antigravity_brain_dir: dir.join("brain"),
            };
            Self { dir, paths, store }
        }

        fn open_hub(&self) -> Connection {
            Connection::open(&self.paths.hub_db).unwrap()
        }
    }

    impl Drop for TempEnv {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn insert_hub_kv(conn: &Connection, bucket: &str, id: &str, payload: &str) {
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload) VALUES (?1, ?2, ?3)",
            params![bucket, id, payload],
        )
        .unwrap();
    }

    fn make_job(
        id: &str,
        enabled: bool,
        next_run_at_ms: Option<i64>,
        updated_at_ms: i64,
    ) -> AutomationJob {
        AutomationJob {
            id: id.to_string(),
            name: format!("Job {id}"),
            enabled,
            auto_approve: false,
            title_timestamp: None,
            trigger_kind: AutomationTriggerKind::Schedule,
            schedule: AutomationSchedule::default(),
            action: AutomationAction::default(),
            next_run_at_ms,
            last_run_at_ms: None,
            last_run_id: String::new(),
            last_run_status: None,
            last_run_message: String::new(),
            last_session_id: String::new(),
            last_workflow_run_id: String::new(),
            created_at_ms: BASE_TS,
            updated_at_ms,
            imported_from_hub: false,
        }
    }

    fn make_run(
        id: &str,
        job_id: &str,
        status: AutomationRunStatus,
        started_at_ms: i64,
    ) -> AutomationRun {
        AutomationRun {
            id: id.to_string(),
            job_id: job_id.to_string(),
            job_name: format!("Job {job_id}"),
            trigger_source: AutomationTriggerSource::Schedule,
            scheduled_for_ms: None,
            status,
            skip_reason: String::new(),
            message: String::new(),
            action_kind: AutomationActionKind::Session,
            project_name: "agent-desk".to_string(),
            session_id: String::new(),
            workflow_run_id: String::new(),
            started_at_ms,
            finished_at_ms: None,
        }
    }

    #[test]
    fn hub_db_jobs_are_coerced_disabled_with_imported_flag_and_stale_dispatching_coerced_to_failed()
    {
        let env = TempEnv::new("hub-coercion");
        let mut job1 = make_job("aut-hub-1", true, Some(BASE_TS + 60_000), BASE_TS + 2_000);
        job1.last_run_id = "aur-hub-1".to_string();
        job1.last_run_status = Some(AutomationRunStatus::Dispatching);
        let mut job2 = make_job("aut-hub-2", true, Some(BASE_TS + 120_000), BASE_TS + 1_000);
        job2.last_run_id = "aur-hub-2".to_string();
        job2.last_run_status = Some(AutomationRunStatus::Dispatching);
        job2.last_run_message = "legacy failure".to_string();

        let mut run = make_run(
            "aur-hub-1",
            "aut-hub-1",
            AutomationRunStatus::Dispatching,
            BASE_TS + 50_000,
        );
        run.message = "starting".to_string();

        {
            let conn = env.open_hub();
            insert_hub_kv(
                &conn,
                BUCKET_AUTOMATION_JOB,
                &job1.id,
                &serde_json::to_string(&job1).unwrap(),
            );
            insert_hub_kv(
                &conn,
                BUCKET_AUTOMATION_JOB,
                &job2.id,
                &serde_json::to_string(&job2).unwrap(),
            );
            insert_hub_kv(
                &conn,
                BUCKET_AUTOMATION_RUN,
                &run.id,
                &serde_json::to_string(&run).unwrap(),
            );
        }
        let hub_bytes_before = std::fs::read(&env.paths.hub_db).unwrap();
        let hub_len_before = std::fs::metadata(&env.paths.hub_db).unwrap().len();

        let jobs = list_automation_jobs(&env.paths, &env.store).unwrap();
        assert_eq!(jobs.len(), 2);
        let listed1 = jobs.iter().find(|job| job.id == "aut-hub-1").unwrap();
        assert!(!listed1.enabled);
        assert_eq!(listed1.next_run_at_ms, None);
        assert!(listed1.imported_from_hub);
        assert_eq!(listed1.last_run_status, Some(AutomationRunStatus::Failed));
        assert_eq!(listed1.last_run_message, "Interrupted in legacy hub.db");
        let listed2 = jobs.iter().find(|job| job.id == "aut-hub-2").unwrap();
        assert!(!listed2.enabled);
        assert_eq!(listed2.next_run_at_ms, None);
        assert!(listed2.imported_from_hub);
        assert_eq!(listed2.last_run_status, Some(AutomationRunStatus::Failed));
        assert_eq!(listed2.last_run_message, "legacy failure");

        let fetched = get_automation_job(&env.paths, &env.store, "aut-hub-1")
            .unwrap()
            .expect("hub job is visible");
        assert_eq!(fetched, *listed1);

        let runs = list_automation_runs(&env.paths, &env.store, None, None).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, "aur-hub-1");
        assert_eq!(runs[0].status, AutomationRunStatus::Failed);
        assert_eq!(runs[0].message, "Interrupted in legacy hub.db");
        let fetched_run = get_automation_run(&env.paths, &env.store, "aur-hub-1")
            .unwrap()
            .expect("hub run is visible");
        assert_eq!(fetched_run, runs[0]);

        for bucket in [
            BUCKET_AUTOMATION_JOB,
            BUCKET_AUTOMATION_RUN,
            BUCKET_DELETED_AUTOMATION_JOB,
            BUCKET_DELETED_AUTOMATION_RUN,
        ] {
            assert!(
                env.store.list_bucket(bucket).unwrap().is_empty(),
                "state bucket {bucket} must remain empty"
            );
        }

        let hub_bytes_after = std::fs::read(&env.paths.hub_db).unwrap();
        let hub_len_after = std::fs::metadata(&env.paths.hub_db).unwrap().len();
        assert_eq!(hub_bytes_before, hub_bytes_after);
        assert_eq!(hub_len_before, hub_len_after);
    }

    #[test]
    fn state_db_upsert_overrides_hub_job_and_clears_imported_flag() {
        let env = TempEnv::new("state-override");
        let hub_job = make_job("aut-override", true, Some(BASE_TS + 5_000), BASE_TS + 2_000);
        {
            let conn = env.open_hub();
            insert_hub_kv(
                &conn,
                BUCKET_AUTOMATION_JOB,
                &hub_job.id,
                &serde_json::to_string(&hub_job).unwrap(),
            );
        }
        let hub_bytes_before = std::fs::read(&env.paths.hub_db).unwrap();

        env.store
            .set_kv(
                BUCKET_DELETED_AUTOMATION_JOB,
                "aut-override",
                r#"{"deletedAt":1}"#,
            )
            .unwrap();
        assert!(
            get_automation_job(&env.paths, &env.store, "aut-override")
                .unwrap()
                .is_none()
        );
        assert!(
            list_automation_jobs(&env.paths, &env.store)
                .unwrap()
                .is_empty()
        );

        let mut state_job = make_job("aut-override", true, Some(BASE_TS + 1_234), BASE_TS + 9_000);
        state_job.imported_from_hub = true;
        upsert_automation_job(&env.store, &state_job).unwrap();

        assert!(
            env.store
                .get_kv(BUCKET_DELETED_AUTOMATION_JOB, "aut-override")
                .unwrap()
                .is_none()
        );
        let got = get_automation_job(&env.paths, &env.store, "aut-override")
            .unwrap()
            .expect("state override is visible");
        assert!(got.enabled);
        assert_eq!(got.next_run_at_ms, Some(BASE_TS + 1_234));
        assert!(!got.imported_from_hub);
        let listed = list_automation_jobs(&env.paths, &env.store).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0], got);
        assert!(!listed[0].imported_from_hub);

        let raw = env
            .store
            .get_kv(BUCKET_AUTOMATION_JOB, "aut-override")
            .unwrap()
            .expect("stored payload");
        let stored: AutomationJob = serde_json::from_str(&raw).unwrap();
        assert!(!stored.imported_from_hub);

        assert_eq!(std::fs::read(&env.paths.hub_db).unwrap(), hub_bytes_before);
    }

    #[test]
    fn list_jobs_sorts_enabled_by_next_run_asc_then_disabled_by_updated_desc() {
        let env = TempEnv::new("sort-jobs");
        let jobs = [
            make_job("e-none-b", true, None, BASE_TS),
            make_job("d-old", false, None, BASE_TS + 1_000),
            make_job("e-late", true, Some(BASE_TS + 3_000), BASE_TS),
            make_job("d-new-b", false, None, BASE_TS + 5_000),
            make_job("e-early-b", true, Some(BASE_TS + 1_000), BASE_TS),
            make_job("d-new-a", false, None, BASE_TS + 5_000),
            make_job("e-none-a", true, None, BASE_TS),
            make_job("e-early-a", true, Some(BASE_TS + 1_000), BASE_TS),
        ];
        for job in &jobs {
            upsert_automation_job(&env.store, job).unwrap();
        }

        let listed = list_automation_jobs(&env.paths, &env.store).unwrap();
        let ids: Vec<&str> = listed.iter().map(|job| job.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "e-early-a",
                "e-early-b",
                "e-late",
                "e-none-a",
                "e-none-b",
                "d-new-a",
                "d-new-b",
                "d-old",
            ]
        );
    }

    #[test]
    fn delete_job_cascades_runs_and_tombstones_hub_records_without_modifying_hub_db() {
        let env = TempEnv::new("delete-cascade");
        let hub_shared = make_job("aut-shared", true, Some(BASE_TS + 30_000), BASE_TS + 200);
        let hub_other = make_job("aut-other", true, Some(BASE_TS + 40_000), BASE_TS + 100);
        let hub_run_only = make_run(
            "aur-hub-only",
            "aut-shared",
            AutomationRunStatus::Triggered,
            BASE_TS + 500,
        );
        let hub_run_both = make_run(
            "aur-both",
            "aut-shared",
            AutomationRunStatus::Triggered,
            BASE_TS + 400,
        );
        let hub_run_other = make_run(
            "aur-other",
            "aut-other",
            AutomationRunStatus::Triggered,
            BASE_TS + 300,
        );
        {
            let conn = env.open_hub();
            insert_hub_kv(
                &conn,
                BUCKET_AUTOMATION_JOB,
                &hub_shared.id,
                &serde_json::to_string(&hub_shared).unwrap(),
            );
            insert_hub_kv(
                &conn,
                BUCKET_AUTOMATION_JOB,
                &hub_other.id,
                &serde_json::to_string(&hub_other).unwrap(),
            );
            for run in [&hub_run_only, &hub_run_both, &hub_run_other] {
                insert_hub_kv(
                    &conn,
                    BUCKET_AUTOMATION_RUN,
                    &run.id,
                    &serde_json::to_string(run).unwrap(),
                );
            }
        }
        let hub_bytes_before = std::fs::read(&env.paths.hub_db).unwrap();
        let hub_len_before = std::fs::metadata(&env.paths.hub_db).unwrap().len();

        upsert_automation_job(
            &env.store,
            &make_job("aut-shared", true, Some(BASE_TS + 25_000), BASE_TS + 300),
        )
        .unwrap();
        upsert_automation_run(
            &env.store,
            &make_run(
                "aur-state-only",
                "aut-shared",
                AutomationRunStatus::Triggered,
                BASE_TS + 450,
            ),
        )
        .unwrap();
        upsert_automation_run(
            &env.store,
            &make_run(
                "aur-both",
                "aut-shared",
                AutomationRunStatus::Skipped,
                BASE_TS + 400,
            ),
        )
        .unwrap();

        assert_eq!(
            list_automation_jobs(&env.paths, &env.store).unwrap().len(),
            2
        );
        assert_eq!(
            list_automation_runs(&env.paths, &env.store, None, None)
                .unwrap()
                .len(),
            4
        );

        assert!(
            delete_automation_job(&env.paths, &env.store, "aut-shared", BASE_TS + 90_000).unwrap()
        );

        assert!(
            get_automation_job(&env.paths, &env.store, "aut-shared")
                .unwrap()
                .is_none()
        );
        let remaining_jobs = list_automation_jobs(&env.paths, &env.store).unwrap();
        assert_eq!(remaining_jobs.len(), 1);
        assert_eq!(remaining_jobs[0].id, "aut-other");
        assert!(!remaining_jobs[0].enabled);
        assert!(remaining_jobs[0].imported_from_hub);

        let remaining_runs = list_automation_runs(&env.paths, &env.store, None, None).unwrap();
        assert_eq!(remaining_runs.len(), 1);
        assert_eq!(remaining_runs[0].id, "aur-other");
        assert!(
            list_automation_runs(&env.paths, &env.store, Some("aut-shared"), None)
                .unwrap()
                .is_empty()
        );
        for id in ["aur-hub-only", "aur-both", "aur-state-only"] {
            assert!(
                get_automation_run(&env.paths, &env.store, id)
                    .unwrap()
                    .is_none(),
                "run {id} should be hidden"
            );
        }
        assert!(
            get_automation_run(&env.paths, &env.store, "aur-other")
                .unwrap()
                .is_some()
        );

        assert!(
            env.store
                .list_bucket(BUCKET_AUTOMATION_JOB)
                .unwrap()
                .is_empty()
        );
        assert!(
            env.store
                .list_bucket(BUCKET_AUTOMATION_RUN)
                .unwrap()
                .is_empty()
        );
        let deleted_job_ids: Vec<String> = env
            .store
            .list_bucket(BUCKET_DELETED_AUTOMATION_JOB)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(deleted_job_ids, vec!["aut-shared".to_string()]);
        let deleted_run_ids: Vec<String> = env
            .store
            .list_bucket(BUCKET_DELETED_AUTOMATION_RUN)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            deleted_run_ids,
            vec!["aur-both".to_string(), "aur-hub-only".to_string()]
        );

        assert!(
            !delete_automation_job(&env.paths, &env.store, "aut-shared", BASE_TS + 90_001).unwrap()
        );
        assert!(!delete_automation_job(&env.paths, &env.store, "  ", BASE_TS + 90_002).unwrap());

        assert!(
            delete_automation_job(&env.paths, &env.store, "aut-other", BASE_TS + 90_003).unwrap()
        );
        assert!(
            list_automation_jobs(&env.paths, &env.store)
                .unwrap()
                .is_empty()
        );
        assert!(
            list_automation_runs(&env.paths, &env.store, None, None)
                .unwrap()
                .is_empty()
        );
        let deleted_run_ids_after: Vec<String> = env
            .store
            .list_bucket(BUCKET_DELETED_AUTOMATION_RUN)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            deleted_run_ids_after,
            vec![
                "aur-both".to_string(),
                "aur-hub-only".to_string(),
                "aur-other".to_string(),
            ]
        );

        let hub_bytes_after = std::fs::read(&env.paths.hub_db).unwrap();
        let hub_len_after = std::fs::metadata(&env.paths.hub_db).unwrap().len();
        assert_eq!(hub_bytes_before, hub_bytes_after);
        assert_eq!(hub_len_before, hub_len_after);
    }

    #[test]
    fn list_runs_excludes_tombstoned_run_ids_and_runs_of_tombstoned_jobs() {
        let env = TempEnv::new("tombstone-run-filter");
        {
            let conn = env.open_hub();
            for (id, job_id) in [
                ("aur-tomb-run", "aut-live"),
                ("aur-tomb-job", "aut-dead"),
                ("aur-visible", "aut-live"),
            ] {
                let run = make_run(id, job_id, AutomationRunStatus::Triggered, BASE_TS + 100);
                insert_hub_kv(
                    &conn,
                    BUCKET_AUTOMATION_RUN,
                    id,
                    &serde_json::to_string(&run).unwrap(),
                );
            }
        }
        env.store
            .set_kv(
                BUCKET_DELETED_AUTOMATION_RUN,
                "aur-tomb-run",
                r#"{"deletedAt":1}"#,
            )
            .unwrap();
        env.store
            .set_kv(
                BUCKET_DELETED_AUTOMATION_JOB,
                "aut-dead",
                r#"{"deletedAt":1}"#,
            )
            .unwrap();

        let runs = list_automation_runs(&env.paths, &env.store, None, None).unwrap();
        let ids: Vec<&str> = runs.iter().map(|run| run.id.as_str()).collect();
        assert_eq!(ids, vec!["aur-visible"]);
        assert!(
            get_automation_run(&env.paths, &env.store, "aur-tomb-run")
                .unwrap()
                .is_none()
        );
        assert!(
            get_automation_run(&env.paths, &env.store, "aur-tomb-job")
                .unwrap()
                .is_none()
        );
        assert!(
            get_automation_run(&env.paths, &env.store, "aur-visible")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn list_state_automation_runs_inspects_only_state_db() {
        let env = TempEnv::new("state-runs-only");
        {
            let conn = env.open_hub();
            let hub_run = make_run(
                "aur-hub",
                "aut-1",
                AutomationRunStatus::Dispatching,
                BASE_TS + 100,
            );
            insert_hub_kv(
                &conn,
                BUCKET_AUTOMATION_RUN,
                &hub_run.id,
                &serde_json::to_string(&hub_run).unwrap(),
            );
        }
        let state_run = make_run(
            "aur-state",
            "aut-1",
            AutomationRunStatus::Dispatching,
            BASE_TS + 200,
        );
        upsert_automation_run(&env.store, &state_run).unwrap();

        let runs = list_state_automation_runs(&env.store).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, "aur-state");
        assert_eq!(runs[0].status, AutomationRunStatus::Dispatching);
    }

    #[test]
    fn upsert_run_prunes_oldest_terminal_runs_beyond_200_exempting_dispatching() {
        let env = TempEnv::new("prune-runs");
        for idx in 1..=3 {
            let run = make_run(
                &format!("run-disp-{idx}"),
                "aut-1",
                AutomationRunStatus::Dispatching,
                BASE_TS + idx,
            );
            upsert_automation_run(&env.store, &run).unwrap();
        }
        for idx in 1..=202 {
            let run = make_run(
                &format!("run-term-{idx:03}"),
                "aut-1",
                AutomationRunStatus::Triggered,
                BASE_TS + 100 + idx * 10,
            );
            upsert_automation_run(&env.store, &run).unwrap();
        }

        let stored = env.store.list_bucket(BUCKET_AUTOMATION_RUN).unwrap();
        assert_eq!(stored.len(), MAX_STORED_AUTOMATION_RUNS);
        let stored_ids: Vec<String> = stored.into_iter().map(|(id, _)| id).collect();
        for idx in 1..=3 {
            let id = format!("run-disp-{idx}");
            assert!(
                stored_ids.iter().any(|stored_id| stored_id == &id),
                "dispatching run {id} must survive pruning"
            );
        }
        for idx in 1..=5 {
            let id = format!("run-term-{idx:03}");
            assert!(
                !stored_ids.iter().any(|stored_id| stored_id == &id),
                "oldest terminal run {id} must be pruned"
            );
            assert!(
                get_automation_run(&env.paths, &env.store, &id)
                    .unwrap()
                    .is_none()
            );
        }
        for idx in 6..=202 {
            let id = format!("run-term-{idx:03}");
            assert!(
                stored_ids.iter().any(|stored_id| stored_id == &id),
                "terminal run {id} must be retained"
            );
        }

        let listed = list_state_automation_runs(&env.store).unwrap();
        assert_eq!(listed.len(), MAX_STORED_AUTOMATION_RUNS);
        assert_eq!(
            listed
                .iter()
                .filter(|run| run.status == AutomationRunStatus::Dispatching)
                .count(),
            3
        );
        assert_eq!(
            listed
                .iter()
                .filter(|run| run.status != AutomationRunStatus::Dispatching)
                .count(),
            197
        );
    }
}
