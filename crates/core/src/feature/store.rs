use crate::models::CoreError;
use crate::settings_store::SettingsStore;

use super::FeatureError;
use super::models::Feature;

/// SQLite `state.db` bucket holding persisted [`Feature`] records.
pub const BUCKET_FEATURE: &str = "feature";

/// Lists all features from `state.db`, sorting active features (`Planning`, `WaitingConfirm`,
/// `Running`, `Paused`, or carrying an active/planning run id) ahead of non-active features,
/// then by `updated_at_ms DESC, id ASC`.
pub fn list_features(store: &SettingsStore) -> Result<Vec<Feature>, FeatureError> {
    let mut features = store.with_transaction(|tx| {
        let mut out = Vec::new();
        for (raw_id, payload) in tx.list_bucket(BUCKET_FEATURE)? {
            let Ok(mut feature) = serde_json::from_str::<Feature>(&payload) else {
                continue;
            };
            let id = resolve_record_id(&feature.id, &raw_id);
            if id.is_empty() {
                continue;
            }
            feature.id = id;
            out.push(feature);
        }
        Ok(out)
    })?;

    features.sort_by(|a, b| {
        is_feature_active_for_sort(b)
            .cmp(&is_feature_active_for_sort(a))
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(features)
}

/// Fetches a single feature by ID from `state.db`.
pub fn get_feature(store: &SettingsStore, id: &str) -> Result<Option<Feature>, FeatureError> {
    let fid = id.trim();
    if fid.is_empty() {
        return Ok(None);
    }
    let found = store.with_transaction(|tx| {
        let Some(payload) = tx.get_kv(BUCKET_FEATURE, fid)? else {
            return Ok(None);
        };
        let Ok(mut feature) = serde_json::from_str::<Feature>(&payload) else {
            return Ok(None);
        };
        feature.id = fid.to_string();
        Ok(Some(feature))
    })?;
    Ok(found)
}

/// Inserts or updates a feature record in `state.db`.
pub fn upsert_feature(store: &SettingsStore, feature: &Feature) -> Result<(), FeatureError> {
    let fid = feature.id.trim();
    if fid.is_empty() {
        return Err(FeatureError::InvalidInput {
            code: "invalid_feature_id",
            message: "Feature id is required".to_string(),
        });
    }
    let mut normalized = feature.clone();
    normalized.id = fid.to_string();
    let payload = serde_json::to_string(&normalized).map_err(|err| {
        FeatureError::Storage(CoreError::Parse(format!(
            "failed to serialize {BUCKET_FEATURE} payload: {err}"
        )))
    })?;
    store.with_transaction(|tx| {
        tx.set_kv(BUCKET_FEATURE, fid, &payload)?;
        Ok(())
    })?;
    Ok(())
}

/// Deletes a feature record by ID from `state.db`.
pub fn delete_feature(store: &SettingsStore, id: &str) -> Result<(), FeatureError> {
    let fid = id.trim();
    if fid.is_empty() {
        return Err(FeatureError::NotFound {
            code: "feature_not_found",
            message: "Feature not found".to_string(),
        });
    }
    store.with_transaction(|tx| {
        if tx.get_kv(BUCKET_FEATURE, fid)?.is_none() {
            return Ok(Err(FeatureError::NotFound {
                code: "feature_not_found",
                message: format!("Feature '{fid}' not found"),
            }));
        }
        tx.delete_kv(BUCKET_FEATURE, fid)?;
        Ok(Ok(()))
    })?
}

fn is_feature_active_for_sort(feature: &Feature) -> bool {
    feature.progress(None).status.is_active()
        || !feature.active_run_id.trim().is_empty()
        || !feature.planning_run_id.trim().is_empty()
}

fn resolve_record_id(struct_id: &str, raw_id: &str) -> String {
    let trimmed = struct_id.trim();
    if trimmed.is_empty() {
        raw_id.trim().to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feature::FeatureError;
    use crate::feature::models::{Feature, FeatureTask, FeatureTaskStatus};
    use crate::settings_store::SettingsStore;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempStore {
        dir: PathBuf,
        store: SettingsStore,
    }

    impl TempStore {
        fn new(label: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-feature-store-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let store = SettingsStore::open(dir.join("state.db")).unwrap();
            Self { dir, store }
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn make_task(id: &str, status: FeatureTaskStatus) -> FeatureTask {
        FeatureTask {
            id: id.to_string(),
            title: format!("Task {id}"),
            status,
            ..Default::default()
        }
    }

    #[test]
    fn store_crud_and_active_first_sort() {
        const BASE_TS: i64 = 1_796_800_000_000;
        let env = TempStore::new("crud-sort");

        let done_new = Feature {
            id: "feat-done".to_string(),
            title: "Done Feature".to_string(),
            confirmed: true,
            tasks: vec![make_task("t1", FeatureTaskStatus::Done)],
            updated_at_ms: BASE_TS + 9_000,
            ..Default::default()
        };
        let draft_b = Feature {
            id: "feat-draft-b".to_string(),
            title: "Draft B".to_string(),
            confirmed: false,
            updated_at_ms: BASE_TS + 5_000,
            ..Default::default()
        };
        let draft_a = Feature {
            id: "feat-draft-a".to_string(),
            title: "Draft A".to_string(),
            confirmed: false,
            updated_at_ms: BASE_TS + 5_000,
            ..Default::default()
        };
        let waiting = Feature {
            id: "feat-waiting".to_string(),
            title: "Waiting Feature".to_string(),
            confirmed: true,
            tasks: vec![make_task("t1", FeatureTaskStatus::Review)],
            updated_at_ms: BASE_TS + 3_000,
            ..Default::default()
        };
        let running = Feature {
            id: "feat-running".to_string(),
            title: "Running Feature".to_string(),
            confirmed: true,
            tasks: vec![make_task("t1", FeatureTaskStatus::Doing)],
            updated_at_ms: BASE_TS + 1_000,
            ..Default::default()
        };
        let ready_active_run = Feature {
            id: "feat-ready-run".to_string(),
            title: "Active Run Pending First Task".to_string(),
            confirmed: true,
            active_run_id: "wfr-1".to_string(),
            tasks: vec![make_task("t1", FeatureTaskStatus::Todo)],
            updated_at_ms: BASE_TS + 2_000,
            ..Default::default()
        };

        for feat in [
            &done_new,
            &draft_b,
            &draft_a,
            &waiting,
            &running,
            &ready_active_run,
        ] {
            upsert_feature(&env.store, feat).unwrap();
        }

        // Verify stored under bucket "feature".
        let raw_entries = env
            .store
            .with_transaction(|tx| tx.list_bucket("feature"))
            .unwrap();
        assert_eq!(raw_entries.len(), 6);

        // Active (WaitingConfirm, Ready+active_run_id, Running) before non-active (Done, Draft A, Draft B),
        // then updated_at_ms DESC, id ASC.
        let list = list_features(&env.store).unwrap();
        let ids: Vec<&str> = list.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "feat-waiting",
                "feat-ready-run",
                "feat-running",
                "feat-done",
                "feat-draft-a",
                "feat-draft-b",
            ]
        );

        // Get existing / missing / blank.
        let fetched = get_feature(&env.store, "  feat-running  ").unwrap();
        assert_eq!(
            fetched.as_ref().map(|f| f.id.as_str()),
            Some("feat-running")
        );
        assert!(get_feature(&env.store, "feat-missing").unwrap().is_none());
        assert!(get_feature(&env.store, "   ").unwrap().is_none());

        // Reject blank ID on upsert.
        let invalid = Feature {
            id: "   ".to_string(),
            ..Default::default()
        };
        assert!(matches!(
            upsert_feature(&env.store, &invalid),
            Err(FeatureError::InvalidInput { .. })
        ));

        // Update existing feature.
        let mut updated = running.clone();
        updated.title = "Running Updated".to_string();
        upsert_feature(&env.store, &updated).unwrap();
        assert_eq!(
            get_feature(&env.store, "feat-running")
                .unwrap()
                .unwrap()
                .title,
            "Running Updated"
        );

        // Delete removes cleanly; deleting again or blank returns NotFound.
        delete_feature(&env.store, "feat-running").unwrap();
        assert!(get_feature(&env.store, "feat-running").unwrap().is_none());
        assert!(matches!(
            delete_feature(&env.store, "feat-running"),
            Err(FeatureError::NotFound { .. })
        ));
        assert!(matches!(
            delete_feature(&env.store, "  "),
            Err(FeatureError::NotFound { .. })
        ));
    }
}
