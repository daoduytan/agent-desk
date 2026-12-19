use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use crate::gitforge::models::{
    GitAccountPublic, GitAccountRecord, PRCherryPickLink, SeenPRState, WatchedRepo, now_epoch_ms,
};
use crate::gitforge::transport::GitForgeError;
use crate::hub_reader::open_sqlite_readonly;
use crate::models::CoreError;
use crate::settings_store::{SettingsStore, SettingsTx};

pub const BUCKET_GIT_ACCOUNT: &str = "git_account";
pub const BUCKET_GIT_REPO: &str = "git_repo";
pub const BUCKET_GIT_PR_SEEN: &str = "git_pr_seen";
pub const BUCKET_GIT_PR_LINKS: &str = "git_pr_links";
pub const BUCKET_DELETED_GIT_ACCOUNT: &str = "deleted_git_account";
pub const BUCKET_DELETED_GIT_REPO: &str = "deleted_git_repo";

const HUB_GITFORGE_BUCKETS_SQL: &str =
    "SELECT bucket, id, payload FROM kv_records WHERE bucket IN (
    'git_account',
    'git_repo',
    'git_pr_seen',
    'git_pr_links'
)";

const STATE_GITFORGE_BUCKETS: [&str; 6] = [
    BUCKET_GIT_ACCOUNT,
    BUCKET_GIT_REPO,
    BUCKET_GIT_PR_SEEN,
    BUCKET_GIT_PR_LINKS,
    BUCKET_DELETED_GIT_ACCOUNT,
    BUCKET_DELETED_GIT_REPO,
];

/// Merged GitForge persistence view reading legacy `hub.db` strictly read-only
/// and applying all writes/tombstones onto `state.db`.
#[derive(Debug, Clone, Default)]
pub struct GitForgePersistedSnapshot {
    pub accounts: HashMap<String, GitAccountRecord>,
    pub repos: HashMap<String, WatchedRepo>,
    pub seen_prs: HashMap<String, HashMap<i64, SeenPRState>>,
    pub pr_links: HashMap<String, HashMap<i64, PRCherryPickLink>>,
}

#[derive(Debug, Clone, Default)]
struct RawBuckets {
    accounts: HashMap<String, GitAccountRecord>,
    repos: HashMap<String, WatchedRepo>,
    seen_prs: HashMap<String, HashMap<i64, SeenPRState>>,
    pr_links: HashMap<String, HashMap<i64, PRCherryPickLink>>,
    deleted_accounts: HashSet<String>,
    deleted_repos: HashSet<String>,
}

/// Overlay persistence layer for GitForge accounts, watched repos, seen PRs, and cherry-pick links.
#[derive(Debug, Clone)]
pub struct GitForgeStore {
    hub_db_path: PathBuf,
    settings_store: Arc<SettingsStore>,
}

impl GitForgeStore {
    /// Creates a store backed by read-only `hub_db_path` and writable `settings_store` (`state.db`).
    pub fn new(hub_db_path: PathBuf, settings_store: Arc<SettingsStore>) -> Self {
        Self {
            hub_db_path,
            settings_store,
        }
    }

    /// Loads the effective merged snapshot from `hub.db` (read-only) overlaid with `state.db`.
    pub fn load_snapshot(&self) -> Result<GitForgePersistedSnapshot, GitForgeError> {
        let hub = read_hub_gitforge_buckets(&self.hub_db_path);
        let state = self
            .settings_store
            .with_transaction(read_state_gitforge_buckets_tx)
            .map_err(|err| GitForgeError::Storage(err.to_string()))?;
        Ok(merge_gitforge_buckets(hub, state))
    }

    pub fn list_accounts(&self) -> Result<Vec<GitAccountRecord>, GitForgeError> {
        let snap = self.load_snapshot()?;
        let mut out: Vec<GitAccountRecord> = snap.accounts.into_values().collect();
        out.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    pub fn list_accounts_public(&self) -> Result<Vec<GitAccountPublic>, GitForgeError> {
        Ok(self
            .list_accounts()?
            .into_iter()
            .map(|a| a.to_public())
            .collect())
    }

    pub fn get_account(&self, id: &str) -> Result<Option<GitAccountRecord>, GitForgeError> {
        let clean_id = id.trim();
        if clean_id.is_empty() {
            return Ok(None);
        }
        Ok(self.load_snapshot()?.accounts.remove(clean_id))
    }

    pub fn upsert_account(
        &self,
        mut acc: GitAccountRecord,
    ) -> Result<GitAccountRecord, GitForgeError> {
        acc.id = acc.id.trim().to_string();
        if acc.id.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "git account id is required".to_string(),
            ));
        }
        if acc.created_at <= 0 {
            acc.created_at = now_epoch_ms();
        }
        let payload = to_json(&acc)?;
        let id = acc.id.clone();

        self.settings_store
            .with_transaction(move |tx| {
                tx.set_kv(BUCKET_GIT_ACCOUNT, &id, &payload)?;
                tx.delete_kv(BUCKET_DELETED_GIT_ACCOUNT, &id)?;
                Ok(())
            })
            .map_err(|err| GitForgeError::Storage(err.to_string()))?;

        Ok(acc)
    }

    /// Deletes a Git account and cascades deletion to all watched repos, seen-PR maps,
    /// and cherry-pick links owned by that account.
    pub fn delete_account(&self, id: &str) -> Result<Vec<String>, GitForgeError> {
        let clean_id = id.trim().to_string();
        if clean_id.is_empty() {
            return Ok(Vec::new());
        }
        let snap = self.load_snapshot()?;
        let repo_ids: Vec<String> = snap
            .repos
            .values()
            .filter(|r| r.account_id == clean_id)
            .map(|r| r.id.clone())
            .collect();
        let deleted_payload = serde_json::json!({ "deletedAt": now_epoch_ms() }).to_string();
        let repo_ids_clone = repo_ids.clone();

        self.settings_store
            .with_transaction(move |tx| {
                tx.delete_kv(BUCKET_GIT_ACCOUNT, &clean_id)?;
                tx.set_kv(BUCKET_DELETED_GIT_ACCOUNT, &clean_id, &deleted_payload)?;
                for repo_id in &repo_ids_clone {
                    tx.delete_kv(BUCKET_GIT_REPO, repo_id)?;
                    tx.delete_kv(BUCKET_GIT_PR_SEEN, repo_id)?;
                    tx.delete_kv(BUCKET_GIT_PR_LINKS, repo_id)?;
                    tx.set_kv(BUCKET_DELETED_GIT_REPO, repo_id, &deleted_payload)?;
                }
                Ok(())
            })
            .map_err(|err| GitForgeError::Storage(err.to_string()))?;

        Ok(repo_ids)
    }

    pub fn list_watched_repos(&self) -> Result<Vec<WatchedRepo>, GitForgeError> {
        let snap = self.load_snapshot()?;
        let mut out: Vec<WatchedRepo> = snap.repos.into_values().collect();
        out.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    pub fn get_watched_repo(&self, id: &str) -> Result<Option<WatchedRepo>, GitForgeError> {
        let clean_id = id.trim();
        if clean_id.is_empty() {
            return Ok(None);
        }
        Ok(self.load_snapshot()?.repos.remove(clean_id))
    }

    pub fn upsert_watched_repo(&self, mut repo: WatchedRepo) -> Result<WatchedRepo, GitForgeError> {
        repo.id = repo.id.trim().to_string();
        if repo.id.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "watched repo id is required".to_string(),
            ));
        }
        if repo.created_at <= 0 {
            repo.created_at = now_epoch_ms();
        }
        let mut persisted = repo;
        persisted.open_pr_count = 0;

        let payload = to_json(&persisted)?;
        let id = persisted.id.clone();

        self.settings_store
            .with_transaction(move |tx| {
                tx.set_kv(BUCKET_GIT_REPO, &id, &payload)?;
                tx.delete_kv(BUCKET_DELETED_GIT_REPO, &id)?;
                Ok(())
            })
            .map_err(|err| GitForgeError::Storage(err.to_string()))?;

        Ok(persisted)
    }

    pub fn delete_watched_repo(&self, id: &str) -> Result<(), GitForgeError> {
        let clean_id = id.trim().to_string();
        if clean_id.is_empty() {
            return Ok(());
        }
        let deleted_payload = serde_json::json!({ "deletedAt": now_epoch_ms() }).to_string();

        self.settings_store
            .with_transaction(move |tx| {
                tx.delete_kv(BUCKET_GIT_REPO, &clean_id)?;
                tx.delete_kv(BUCKET_GIT_PR_SEEN, &clean_id)?;
                tx.delete_kv(BUCKET_GIT_PR_LINKS, &clean_id)?;
                tx.set_kv(BUCKET_DELETED_GIT_REPO, &clean_id, &deleted_payload)?;
                Ok(())
            })
            .map_err(|err| GitForgeError::Storage(err.to_string()))?;

        Ok(())
    }

    pub fn get_seen_prs(&self, repo_id: &str) -> Result<HashMap<i64, SeenPRState>, GitForgeError> {
        let clean = repo_id.trim();
        if clean.is_empty() {
            return Ok(HashMap::new());
        }
        Ok(self
            .load_snapshot()?
            .seen_prs
            .remove(clean)
            .unwrap_or_default())
    }

    pub fn save_seen_prs(
        &self,
        repo_id: &str,
        seen: &HashMap<i64, SeenPRState>,
    ) -> Result<(), GitForgeError> {
        let clean = repo_id.trim().to_string();
        if clean.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "repo id is required".to_string(),
            ));
        }
        let payload = to_json(seen)?;
        self.settings_store
            .with_transaction(move |tx| tx.set_kv(BUCKET_GIT_PR_SEEN, &clean, &payload))
            .map_err(|err| GitForgeError::Storage(err.to_string()))
    }

    pub fn get_pr_cherry_pick_links(
        &self,
        repo_id: &str,
    ) -> Result<HashMap<i64, PRCherryPickLink>, GitForgeError> {
        let clean = repo_id.trim();
        if clean.is_empty() {
            return Ok(HashMap::new());
        }
        Ok(self
            .load_snapshot()?
            .pr_links
            .remove(clean)
            .unwrap_or_default())
    }

    pub fn upsert_pr_cherry_pick_link(
        &self,
        repo_id: &str,
        mut link: PRCherryPickLink,
    ) -> Result<(), GitForgeError> {
        let clean = repo_id.trim().to_string();
        if clean.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "repo id is required".to_string(),
            ));
        }
        if link.parent_number <= 0 || link.child_number <= 0 {
            return Err(GitForgeError::InvalidInput(
                "parentNumber and childNumber must be positive".to_string(),
            ));
        }
        if link.parent_number == link.child_number {
            return Err(GitForgeError::InvalidInput(
                "parentNumber and childNumber must differ".to_string(),
            ));
        }
        if link.created_at <= 0 {
            link.created_at = now_epoch_ms();
        }

        let mut current = self.get_pr_cherry_pick_links(&clean)?;
        current.insert(link.child_number, link);
        let payload = to_json(&current)?;

        self.settings_store
            .with_transaction(move |tx| tx.set_kv(BUCKET_GIT_PR_LINKS, &clean, &payload))
            .map_err(|err| GitForgeError::Storage(err.to_string()))
    }
}

fn to_json<T: Serialize>(value: &T) -> Result<String, GitForgeError> {
    serde_json::to_string(value)
        .map_err(|err| GitForgeError::Storage(format!("serialize gitforge record: {err}")))
}

fn read_hub_gitforge_buckets(hub_db_path: &Path) -> RawBuckets {
    if !hub_db_path.exists() {
        return RawBuckets::default();
    }
    let Ok(conn) = open_sqlite_readonly(hub_db_path) else {
        return RawBuckets::default();
    };
    let Ok(mut stmt) = conn.prepare(HUB_GITFORGE_BUCKETS_SQL) else {
        return RawBuckets::default();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    }) else {
        return RawBuckets::default();
    };

    let mut out = RawBuckets::default();
    for row in rows.flatten() {
        apply_bucket_row(&mut out, &row.0, &row.1, &row.2);
    }
    out
}

fn read_state_gitforge_buckets_tx(tx: &SettingsTx<'_>) -> Result<RawBuckets, CoreError> {
    let mut out = RawBuckets::default();
    for bucket in STATE_GITFORGE_BUCKETS {
        for (id, payload) in tx.list_bucket(bucket)? {
            apply_bucket_row(&mut out, bucket, &id, &payload);
        }
    }
    Ok(out)
}

fn apply_bucket_row(out: &mut RawBuckets, bucket: &str, id: &str, payload: &str) {
    let clean_id = id.trim();
    if clean_id.is_empty() {
        return;
    }
    match bucket {
        BUCKET_GIT_ACCOUNT => {
            if let Ok(mut rec) = serde_json::from_str::<GitAccountRecord>(payload) {
                if rec.id.trim().is_empty() {
                    rec.id = clean_id.to_string();
                }
                out.accounts.insert(clean_id.to_string(), rec);
            }
        }
        BUCKET_GIT_REPO => {
            if let Ok(mut repo) = serde_json::from_str::<WatchedRepo>(payload) {
                if repo.id.trim().is_empty() {
                    repo.id = clean_id.to_string();
                }
                repo.open_pr_count = 0;
                out.repos.insert(clean_id.to_string(), repo);
            }
        }
        BUCKET_GIT_PR_SEEN => {
            if let Ok(map) = parse_int_key_map::<SeenPRState>(payload) {
                out.seen_prs.insert(clean_id.to_string(), map);
            }
        }
        BUCKET_GIT_PR_LINKS => {
            if let Ok(map) = parse_int_key_map::<PRCherryPickLink>(payload) {
                out.pr_links.insert(clean_id.to_string(), map);
            }
        }
        BUCKET_DELETED_GIT_ACCOUNT => {
            out.deleted_accounts.insert(clean_id.to_string());
        }
        BUCKET_DELETED_GIT_REPO => {
            out.deleted_repos.insert(clean_id.to_string());
        }
        _ => {}
    }
}

fn parse_int_key_map<V: serde::de::DeserializeOwned>(
    payload: &str,
) -> Result<HashMap<i64, V>, serde_json::Error> {
    let raw: HashMap<String, V> = serde_json::from_str(payload)?;
    let mut out = HashMap::with_capacity(raw.len());
    for (k, v) in raw {
        if let Ok(num) = k.trim().parse::<i64>() {
            out.insert(num, v);
        }
    }
    Ok(out)
}

fn merge_gitforge_buckets(hub: RawBuckets, state: RawBuckets) -> GitForgePersistedSnapshot {
    let mut snap = GitForgePersistedSnapshot::default();

    for (id, acc) in hub.accounts {
        if !state.deleted_accounts.contains(&id) {
            snap.accounts.insert(id, acc);
        }
    }
    for (id, acc) in state.accounts {
        if !state.deleted_accounts.contains(&id) {
            snap.accounts.insert(id, acc);
        }
    }

    for (id, repo) in hub.repos {
        if !state.deleted_repos.contains(&id) && !state.deleted_accounts.contains(&repo.account_id)
        {
            snap.repos.insert(id, repo);
        }
    }
    for (id, repo) in state.repos {
        if !state.deleted_repos.contains(&id) && !state.deleted_accounts.contains(&repo.account_id)
        {
            snap.repos.insert(id, repo);
        }
    }

    for (repo_id, seen) in hub.seen_prs {
        if !state.deleted_repos.contains(&repo_id) && snap.repos.contains_key(&repo_id) {
            snap.seen_prs.insert(repo_id, seen);
        }
    }
    for (repo_id, seen) in state.seen_prs {
        if !state.deleted_repos.contains(&repo_id) && snap.repos.contains_key(&repo_id) {
            snap.seen_prs.insert(repo_id, seen);
        }
    }

    for (repo_id, links) in hub.pr_links {
        if !state.deleted_repos.contains(&repo_id) && snap.repos.contains_key(&repo_id) {
            snap.pr_links.insert(repo_id, links);
        }
    }
    for (repo_id, links) in state.pr_links {
        if !state.deleted_repos.contains(&repo_id) && snap.repos.contains_key(&repo_id) {
            snap.pr_links.insert(repo_id, links);
        }
    }

    snap
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use rusqlite::{Connection, params};

    use super::*;
    use crate::gitforge::models::GitProvider;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-gitforge-store-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seed_hub_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute(
            "CREATE TABLE kv_records (bucket TEXT NOT NULL, id TEXT NOT NULL, payload TEXT NOT NULL, updated_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (bucket, id))",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload) VALUES (?1, ?2, ?3)",
            params![
                BUCKET_GIT_ACCOUNT,
                "acc-hub",
                r#"{"id":"acc-hub","provider":"github","label":"Hub GH","baseUrl":"https://api.github.com","webUrl":"https://github.com","username":"hubuser","token":"ghp_from_hub","createdAt":"2026-12-01T00:00:00Z"}"#
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload) VALUES (?1, ?2, ?3)",
            params![
                BUCKET_GIT_REPO,
                "repo-hub",
                r#"{"id":"repo-hub","accountId":"acc-hub","provider":"github","fullName":"acme/hub-repo","notifyNewPr":true,"createdAt":"2026-12-01T00:01:00Z"}"#
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload) VALUES (?1, ?2, ?3)",
            params![
                BUCKET_GIT_PR_SEEN,
                "repo-hub",
                r#"{"10":{"notifiedReady":true,"lastDraft":false,"seenAt":"2026-12-01T00:02:00Z"}}"#
            ],
        )
        .unwrap();
    }

    #[test]
    fn reads_legacy_hub_db_readonly_and_tombstones_deletions_in_state_db() {
        let dir = temp_dir("overlay");
        let hub_db = dir.join("hub.db");
        let state_db = dir.join("state.db");
        seed_hub_db(&hub_db);
        let hub_before = std::fs::read(&hub_db).unwrap();

        let settings = Arc::new(SettingsStore::open(state_db).unwrap());
        let store = GitForgeStore::new(hub_db.clone(), settings);

        let accounts = store.list_accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].id, "acc-hub");
        assert_eq!(accounts[0].token, "ghp_from_hub");

        let seen = store.get_seen_prs("repo-hub").unwrap();
        assert!(seen.get(&10).is_some_and(|s| s.notified_ready));

        // Delete inherited account: cascades to repo-hub and leaves hub.db untouched!
        let removed_repos = store.delete_account("acc-hub").unwrap();
        assert_eq!(removed_repos, vec!["repo-hub".to_string()]);
        assert!(store.list_accounts().unwrap().is_empty());
        assert!(store.list_watched_repos().unwrap().is_empty());
        assert!(store.get_seen_prs("repo-hub").unwrap().is_empty());

        let hub_after = std::fs::read(&hub_db).unwrap();
        assert_eq!(
            hub_before, hub_after,
            "hub.db must remain strictly read-only"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upserts_accounts_repos_and_cherry_pick_links() {
        let dir = temp_dir("crud");
        let hub_db = dir.join("missing-hub.db");
        let state_db = dir.join("state.db");
        let settings = Arc::new(SettingsStore::open(state_db).unwrap());
        let store = GitForgeStore::new(hub_db, settings);

        store
            .upsert_account(GitAccountRecord {
                id: "acc-1".to_string(),
                provider: GitProvider::Gitlab,
                label: "Work GL".to_string(),
                base_url: "https://gitlab.example.com".to_string(),
                web_url: "https://gitlab.example.com".to_string(),
                username: "dev".to_string(),
                token: "glpat-secret".to_string(),
                created_at: 100,
                ..Default::default()
            })
            .unwrap();
        store
            .upsert_watched_repo(WatchedRepo {
                id: "repo-1".to_string(),
                account_id: "acc-1".to_string(),
                provider: GitProvider::Gitlab,
                full_name: "team/backend".to_string(),
                notify_new_pr: true,
                open_pr_count: 99,
                created_at: 200,
                ..Default::default()
            })
            .unwrap();
        // open_pr_count must be stripped on persistence.
        assert_eq!(
            store
                .get_watched_repo("repo-1")
                .unwrap()
                .unwrap()
                .open_pr_count,
            0
        );

        store
            .upsert_pr_cherry_pick_link(
                "repo-1",
                PRCherryPickLink {
                    parent_number: 12,
                    child_number: 15,
                    target_branch: "staging".to_string(),
                    commit_sha: "abc12345".to_string(),
                    created_at: 300,
                },
            )
            .unwrap();
        let links = store.get_pr_cherry_pick_links("repo-1").unwrap();
        assert_eq!(links.get(&15).map(|l| l.parent_number), Some(12));

        // Self-link rejected.
        assert!(
            store
                .upsert_pr_cherry_pick_link(
                    "repo-1",
                    PRCherryPickLink {
                        parent_number: 15,
                        child_number: 15,
                        ..Default::default()
                    }
                )
                .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
