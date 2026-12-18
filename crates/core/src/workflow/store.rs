use std::collections::{HashMap, HashSet};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::hub_reader::read_hub_workflow_data;
use crate::models::CoreError;
use crate::settings_store::{SettingsStore, SettingsTx};
use crate::workspace::WorkspacePaths;

use super::WorkflowError;
use super::models::{WorkflowRun, WorkflowTemplate};

pub const BUCKET_WORKFLOW_TEMPLATE: &str = "workflow_template";
pub const BUCKET_WORKFLOW_RUN: &str = "workflow_run";
pub const BUCKET_DELETED_WORKFLOW_TEMPLATE: &str = "deleted_workflow_template";
pub const BUCKET_DELETED_WORKFLOW_RUN: &str = "deleted_workflow_run";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeletedWorkflowRecord {
    deleted_at: i64,
}

enum StateOverlayLookup<T> {
    Deleted,
    Found(Box<T>),
    CheckHub,
}

/// Lists all effective workflow templates by overlaying writable `state.db` entries and
/// tombstones on top of read-only `hub.db`, sorted by `updatedAt DESC, id ASC`.
pub fn list_workflow_templates(
    paths: &WorkspacePaths,
    store: &SettingsStore,
) -> Result<Vec<WorkflowTemplate>, WorkflowError> {
    let (hub_templates, _) = read_hub_workflow_data(&paths.hub_db)?;
    let merged = merge_state_overlay(
        store,
        hub_templates,
        BUCKET_WORKFLOW_TEMPLATE,
        BUCKET_DELETED_WORKFLOW_TEMPLATE,
        |tpl| &mut tpl.id,
    )?;

    let mut templates: Vec<WorkflowTemplate> = merged.into_values().collect();
    templates.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(templates)
}

/// Fetches a single workflow template by ID from the `state.db` + `hub.db` overlay.
pub fn get_workflow_template(
    paths: &WorkspacePaths,
    store: &SettingsStore,
    id: &str,
) -> Result<Option<WorkflowTemplate>, WorkflowError> {
    get_overlay_record(
        store,
        BUCKET_WORKFLOW_TEMPLATE,
        BUCKET_DELETED_WORKFLOW_TEMPLATE,
        id,
        |tpl: &mut WorkflowTemplate| &mut tpl.id,
        || Ok(read_hub_workflow_data(&paths.hub_db)?.0),
    )
}

/// Persists or updates a workflow template in `state.db`, clearing any prior tombstone for its ID.
pub fn upsert_workflow_template(
    store: &SettingsStore,
    tpl: &WorkflowTemplate,
) -> Result<(), WorkflowError> {
    let tid = tpl.id.trim();
    if tid.is_empty() {
        return Err(WorkflowError::InvalidInput {
            code: "invalid_template_id",
            message: "Workflow template id is required".to_string(),
        });
    }
    let mut normalized = tpl.clone();
    normalized.id = tid.to_string();
    upsert_overlay_record(
        store,
        BUCKET_WORKFLOW_TEMPLATE,
        BUCKET_DELETED_WORKFLOW_TEMPLATE,
        tid,
        &normalized,
    )
}

/// Deletes a workflow template atomically in `state.db` (recording a tombstone so `hub.db` copies
/// stay hidden without modifying `hub.db`).
pub fn delete_workflow_template(
    paths: &WorkspacePaths,
    store: &SettingsStore,
    id: &str,
    now_ms: i64,
) -> Result<(), WorkflowError> {
    let tid = id.trim();
    if tid.is_empty() {
        return Err(WorkflowError::NotFound {
            code: "workflow_template_not_found",
            message: "Workflow template not found".to_string(),
        });
    }
    let tombstone = serialize_json(
        &DeletedWorkflowRecord { deleted_at: now_ms },
        BUCKET_DELETED_WORKFLOW_TEMPLATE,
    )?;

    let (hub_templates, _) = read_hub_workflow_data(&paths.hub_db)?;
    store.with_transaction(|tx| {
        if tx.get_kv(BUCKET_DELETED_WORKFLOW_TEMPLATE, tid)?.is_some() {
            return Ok(Err(WorkflowError::NotFound {
                code: "workflow_template_not_found",
                message: format!("Workflow template '{tid}' not found"),
            }));
        }
        let exists_in_state = tx.get_kv(BUCKET_WORKFLOW_TEMPLATE, tid)?.is_some();
        let exists_in_hub = hub_templates.contains_key(tid);
        if !exists_in_state && !exists_in_hub {
            return Ok(Err(WorkflowError::NotFound {
                code: "workflow_template_not_found",
                message: format!("Workflow template '{tid}' not found"),
            }));
        }

        tx.delete_kv(BUCKET_WORKFLOW_TEMPLATE, tid)?;
        tx.set_kv(BUCKET_DELETED_WORKFLOW_TEMPLATE, tid, &tombstone)?;
        Ok(Ok(()))
    })?
}

/// Lists all effective workflow runs by overlaying writable `state.db` entries and tombstones
/// onto read-only `hub.db`, sorted active-first then `updatedAt DESC, id ASC`.
pub fn list_workflow_runs(
    paths: &WorkspacePaths,
    store: &SettingsStore,
) -> Result<Vec<WorkflowRun>, WorkflowError> {
    let (_, hub_runs) = read_hub_workflow_data(&paths.hub_db)?;
    let merged = merge_state_overlay(
        store,
        hub_runs,
        BUCKET_WORKFLOW_RUN,
        BUCKET_DELETED_WORKFLOW_RUN,
        |run| &mut run.id,
    )?;

    let mut runs: Vec<WorkflowRun> = merged.into_values().collect();
    runs.sort_by(|a, b| {
        b.status
            .is_active()
            .cmp(&a.status.is_active())
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(runs)
}

/// Returns all active workflow runs plus at most `max_finished` most recent terminal runs.
pub fn list_workflow_runs_for_state(
    paths: &WorkspacePaths,
    store: &SettingsStore,
    max_finished: usize,
) -> Result<Vec<WorkflowRun>, WorkflowError> {
    let all = list_workflow_runs(paths, store)?;
    let mut out = Vec::with_capacity(all.len());
    let mut finished_count = 0usize;
    for run in all {
        if run.status.is_active() {
            out.push(run);
            continue;
        }
        if finished_count < max_finished {
            out.push(run);
            finished_count = finished_count.saturating_add(1);
        }
    }
    Ok(out)
}

/// Fetches a single workflow run by ID from the `state.db` + `hub.db` overlay.
pub fn get_workflow_run(
    paths: &WorkspacePaths,
    store: &SettingsStore,
    id: &str,
) -> Result<Option<WorkflowRun>, WorkflowError> {
    get_overlay_record(
        store,
        BUCKET_WORKFLOW_RUN,
        BUCKET_DELETED_WORKFLOW_RUN,
        id,
        |run: &mut WorkflowRun| &mut run.id,
        || Ok(read_hub_workflow_data(&paths.hub_db)?.1),
    )
}

/// Persists or updates a workflow run in `state.db`, clearing any prior tombstone for its ID.
pub fn upsert_workflow_run(store: &SettingsStore, run: &WorkflowRun) -> Result<(), WorkflowError> {
    let rid = run.id.trim();
    if rid.is_empty() {
        return Err(WorkflowError::InvalidInput {
            code: "invalid_run_id",
            message: "Workflow run id is required".to_string(),
        });
    }
    let mut normalized = run.clone();
    normalized.id = rid.to_string();
    upsert_overlay_record(
        store,
        BUCKET_WORKFLOW_RUN,
        BUCKET_DELETED_WORKFLOW_RUN,
        rid,
        &normalized,
    )
}

/// Persists/updates a workflow run inside an existing transaction.
pub(crate) fn upsert_workflow_run_in_tx(
    tx: &SettingsTx<'_>,
    run: &WorkflowRun,
) -> Result<(), WorkflowError> {
    let rid = run.id.trim();
    if rid.is_empty() {
        return Err(WorkflowError::InvalidInput {
            code: "invalid_run_id",
            message: "Workflow run id is required".to_string(),
        });
    }
    let mut normalized = run.clone();
    normalized.id = rid.to_string();
    let payload = serialize_json(&normalized, BUCKET_WORKFLOW_RUN)?;
    tx.delete_kv(BUCKET_DELETED_WORKFLOW_RUN, rid)?;
    tx.set_kv(BUCKET_WORKFLOW_RUN, rid, &payload)?;
    Ok(())
}

/// Deletes a terminal workflow run atomically in `state.db` with a tombstone, rejecting active
/// runs with [`WorkflowError::Conflict`].
pub fn delete_workflow_run(
    paths: &WorkspacePaths,
    store: &SettingsStore,
    id: &str,
    now_ms: i64,
) -> Result<(), WorkflowError> {
    let rid = id.trim();
    if rid.is_empty() {
        return Err(WorkflowError::NotFound {
            code: "workflow_run_not_found",
            message: "Workflow run not found".to_string(),
        });
    }
    let tombstone = serialize_json(
        &DeletedWorkflowRecord { deleted_at: now_ms },
        BUCKET_DELETED_WORKFLOW_RUN,
    )?;

    let (_, mut hub_runs) = read_hub_workflow_data(&paths.hub_db)?;
    store.with_transaction(|tx| {
        if tx.get_kv(BUCKET_DELETED_WORKFLOW_RUN, rid)?.is_some() {
            return Ok(Err(WorkflowError::NotFound {
                code: "workflow_run_not_found",
                message: format!("Workflow run '{rid}' not found"),
            }));
        }

        let effective_run = if let Some(payload) = tx.get_kv(BUCKET_WORKFLOW_RUN, rid)? {
            serde_json::from_str::<WorkflowRun>(&payload).ok()
        } else {
            hub_runs.remove(rid)
        };

        let Some(run) = effective_run else {
            return Ok(Err(WorkflowError::NotFound {
                code: "workflow_run_not_found",
                message: format!("Workflow run '{rid}' not found"),
            }));
        };

        if run.status.is_active() {
            return Ok(Err(WorkflowError::Conflict {
                code: "workflow_run_active",
                message: format!(
                    "Cannot delete active workflow run '{rid}' (status={})",
                    run.status.as_str()
                ),
            }));
        }

        tx.delete_kv(BUCKET_WORKFLOW_RUN, rid)?;
        tx.set_kv(BUCKET_DELETED_WORKFLOW_RUN, rid, &tombstone)?;
        Ok(Ok(()))
    })?
}

fn merge_state_overlay<T, F>(
    store: &SettingsStore,
    hub_map: HashMap<String, T>,
    item_bucket: &str,
    deleted_bucket: &str,
    id_field: F,
) -> Result<HashMap<String, T>, WorkflowError>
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
) -> Result<Option<T>, WorkflowError>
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

fn upsert_overlay_record<T: Serialize>(
    store: &SettingsStore,
    item_bucket: &str,
    deleted_bucket: &str,
    id: &str,
    value: &T,
) -> Result<(), WorkflowError> {
    let payload = serialize_json(value, item_bucket)?;
    store.with_transaction(|tx| {
        tx.delete_kv(deleted_bucket, id)?;
        tx.set_kv(item_bucket, id, &payload)?;
        Ok(())
    })?;
    Ok(())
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

fn serialize_json<T: Serialize>(value: &T, bucket: &str) -> Result<String, WorkflowError> {
    serde_json::to_string(value).map_err(|err| {
        WorkflowError::Storage(CoreError::Parse(format!(
            "failed to serialize {bucket} payload: {err}"
        )))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_store::SettingsStore;
    use crate::workflow::models::{
        MAX_FINISHED_WORKFLOW_RUNS_IN_STATE, WorkflowRun, WorkflowRunStatus, WorkflowStepKind,
        WorkflowStepRun, WorkflowStepSpec, WorkflowStepStatus, WorkflowTemplate,
    };
    use crate::workspace::WorkspacePaths;
    use rusqlite::{Connection, params};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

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
                "agent-desk-wf-store-{label}-{}-{seq}",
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
    }

    impl Drop for TempEnv {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn make_run(id: &str, status: WorkflowRunStatus, updated_at_ms: i64) -> WorkflowRun {
        WorkflowRun {
            id: id.to_string(),
            name: format!("Run {id}"),
            node_id: "mac-mini-local".to_string(),
            project_name: "agent-desk".to_string(),
            workspace_path: "/ws/agent-desk".to_string(),
            status,
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "s1".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "Hi".to_string(),
                    ..Default::default()
                },
                status: WorkflowStepStatus::Pending,
                ..Default::default()
            }],
            created_at_ms: 1_796_800_001_000,
            updated_at_ms,
            finished_at_ms: (!status.is_active()).then_some(updated_at_ms),
            ..Default::default()
        }
    }

    #[test]
    fn overlay_merges_readonly_hub_db_with_state_db_tombstones_and_caps_finished_at_30() {
        const BASE_TS: i64 = 1_796_800_000_000;
        let env = TempEnv::new("overlay");
        {
            let conn = Connection::open(&env.paths.hub_db).unwrap();
            for (id, name, updated_at) in [
                ("tpl-1", "Hub Template", BASE_TS + 2_000),
                ("tpl-del", "Deleted Hub Template", BASE_TS + 1_500),
            ] {
                let tpl_hub = WorkflowTemplate {
                    id: id.to_string(),
                    name: name.to_string(),
                    steps: vec![WorkflowStepSpec {
                        id: "st-1".to_string(),
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    }],
                    created_at_ms: BASE_TS + 1_000,
                    updated_at_ms: updated_at,
                    ..Default::default()
                };
                conn.execute(
                    "INSERT INTO kv_records (bucket, id, payload) VALUES (?1, ?2, ?3)",
                    params![
                        BUCKET_WORKFLOW_TEMPLATE,
                        tpl_hub.id,
                        serde_json::to_string(&tpl_hub).unwrap()
                    ],
                )
                .unwrap();
            }

            for idx in 1..=35_i64 {
                let id = format!("run-fin-{idx:02}");
                let run = make_run(
                    &id,
                    WorkflowRunStatus::Completed,
                    BASE_TS + 10_000 + idx * 10,
                );
                conn.execute(
                    "INSERT INTO kv_records (bucket, id, payload) VALUES (?1, ?2, ?3)",
                    params![
                        BUCKET_WORKFLOW_RUN,
                        run.id,
                        serde_json::to_string(&run).unwrap()
                    ],
                )
                .unwrap();
            }

            let active_old = make_run("run-act-paused", WorkflowRunStatus::Paused, BASE_TS + 5_000);
            let active_new = make_run(
                "run-act-running",
                WorkflowRunStatus::Running,
                BASE_TS + 6_000,
            );
            for run in [&active_old, &active_new] {
                conn.execute(
                    "INSERT INTO kv_records (bucket, id, payload) VALUES (?1, ?2, ?3)",
                    params![
                        BUCKET_WORKFLOW_RUN,
                        run.id,
                        serde_json::to_string(&run).unwrap()
                    ],
                )
                .unwrap();
            }
        }

        let hub_bytes_before = std::fs::read(&env.paths.hub_db).unwrap();
        let hub_meta_before = std::fs::metadata(&env.paths.hub_db).unwrap();

        // Override template & one finished run in state.db; delete one template & one finished run from hub.db.
        let mut tpl_override = get_workflow_template(&env.paths, &env.store, "tpl-1")
            .unwrap()
            .expect("tpl-1 exists in hub");
        tpl_override.name = "Overridden Template".to_string();
        tpl_override.updated_at_ms = BASE_TS + 9_999;
        upsert_workflow_template(&env.store, &tpl_override).unwrap();

        delete_workflow_template(&env.paths, &env.store, "tpl-del", BASE_TS + 50_000).unwrap();
        assert!(
            get_workflow_template(&env.paths, &env.store, "tpl-del")
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            delete_workflow_template(&env.paths, &env.store, "tpl-del", BASE_TS + 50_001),
            Err(WorkflowError::NotFound { .. })
        ));

        let mut fin_override = make_run("run-fin-01", WorkflowRunStatus::Failed, BASE_TS + 99_999);
        fin_override.error_message = "overridden".to_string();
        upsert_workflow_run(&env.store, &fin_override).unwrap();

        delete_workflow_run(&env.paths, &env.store, "run-fin-35", BASE_TS + 50_000).unwrap();
        assert!(
            get_workflow_run(&env.paths, &env.store, "run-fin-35")
                .unwrap()
                .is_none()
        );

        // Active run deletion must return Conflict.
        let del_active =
            delete_workflow_run(&env.paths, &env.store, "run-act-running", BASE_TS + 50_000);
        assert!(matches!(del_active, Err(WorkflowError::Conflict { .. })));

        let templates = list_workflow_templates(&env.paths, &env.store).unwrap();
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].name, "Overridden Template");

        let state_runs = list_workflow_runs_for_state(
            &env.paths,
            &env.store,
            MAX_FINISHED_WORKFLOW_RUNS_IN_STATE,
        )
        .unwrap();
        // 2 active + 30 finished
        assert_eq!(state_runs.len(), 32);
        assert_eq!(state_runs[0].id, "run-act-running");
        assert_eq!(state_runs[1].id, "run-act-paused");
        // Overridden run-fin-01 has highest updatedAt among finished runs.
        assert_eq!(state_runs[2].id, "run-fin-01");
        assert_eq!(state_runs[2].status, WorkflowRunStatus::Failed);
        // Deleted run-fin-35 is absent; next highest is run-fin-34 down to run-fin-06 (29 items).
        assert_eq!(state_runs[3].id, "run-fin-34");
        assert_eq!(state_runs[31].id, "run-fin-06");
        assert!(!state_runs.iter().any(|r| r.id == "run-fin-35"));

        // hub.db must remain byte-for-byte untouched.
        let hub_bytes_after = std::fs::read(&env.paths.hub_db).unwrap();
        let hub_meta_after = std::fs::metadata(&env.paths.hub_db).unwrap();
        assert_eq!(hub_bytes_before, hub_bytes_after);
        assert_eq!(hub_meta_before.len(), hub_meta_after.len());
    }
}
