use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::RngCore as _;
use url::Url;

use crate::gitdiff::SessionFileDiff;
use crate::gitforge::github::GitHubProvider;
use crate::gitforge::gitlab::GitLabProvider;
use crate::gitforge::lineage::{
    build_repo_parent_links, resolve_root_parent_number, sort_child_pr_summaries,
    sort_pr_summaries, strip_nested_pr_fields,
};
use crate::gitforge::models::{
    CreateRemoteRepoInput, CreatedRemoteRepo, GitAccountPublic, GitAccountRecord,
    GitForgePushAlert, GitForgeStateSnapshot, GitNamespace, GitProvider, LocalRemote,
    PRCherryPickInput, PRCherryPickLink, PRCherryPickResult, PRCreateInput, PRCreateResult,
    PRDetailBundle, PRMergeInput, PRMergeResult, PRReviewInput, PullRequestDetail,
    PullRequestSummary, RemoteRepoCandidate, RepoBranch, SeenPRState, WatchedRepo,
    normalize_git_base_url, now_epoch_ms,
};
use crate::gitforge::store::GitForgeStore;
use crate::gitforge::transport::{GitForgeError, GitForgeHttpTransport};

pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(60);
const DEFAULT_DIFF_CACHE_TTL: Duration = Duration::from_secs(30);
const DEFAULT_MERGED_CACHE_TTL: Duration = Duration::from_secs(60);
const DEFAULT_CLOSED_SUMMARY_CACHE_TTL: Duration = Duration::from_secs(300);
const DEFAULT_OPEN_SUMMARY_CACHE_TTL: Duration = Duration::from_secs(30);
const DEFAULT_RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(60);
const MAX_MISSING_PARENT_LOOKUPS: usize = 10;

static ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Notifier callback implemented by `crates/server` to emit WebSocket, UI, and Web Push updates.
pub trait GitForgeNotifier: Send + Sync {
    fn on_state_changed(&self);
    fn on_push(&self, alert: GitForgePushAlert);
}

/// No-op notifier used in unit tests or headless contexts.
#[derive(Debug, Default)]
pub struct NoopGitForgeNotifier;

impl GitForgeNotifier for NoopGitForgeNotifier {
    fn on_state_changed(&self) {}
    fn on_push(&self, _alert: GitForgePushAlert) {}
}

pub type LocalRemotesCallback = Arc<dyn Fn() -> Vec<LocalRemote> + Send + Sync>;

struct CachedPRDiffs {
    repo_id: String,
    account_id: String,
    expires_at: Instant,
    files: HashMap<String, SessionFileDiff>,
}

struct CachedMergedPRs {
    prs: Vec<PullRequestSummary>,
    expires_at: Instant,
}

struct CachedPRSummary {
    repo_id: String,
    account_id: String,
    summary: PullRequestSummary,
    expires_at: Instant,
}

#[derive(Default)]
struct ManagerCache {
    open_prs: HashMap<String, Vec<PullRequestSummary>>,
    merged_prs: HashMap<String, CachedMergedPRs>,
    pr_summary_cache: HashMap<String, CachedPRSummary>,
    etags: HashMap<String, String>,
    diff_cache: HashMap<String, CachedPRDiffs>,
    backoff_until: HashMap<String, Instant>,
    auth_failed: HashSet<String>,
    repo_poll_locks: HashMap<String, Arc<Mutex<()>>>,
}

/// Coordinates GitHub & GitLab accounts, watched repositories, ETag-aware polling,
/// Web Push deduplication, on-demand PR/MR details & diffs, and cherry-pick lineage.
pub struct GitForgeManager {
    store: GitForgeStore,
    github: GitHubProvider,
    gitlab: GitLabProvider,
    notifier: Arc<dyn GitForgeNotifier>,
    local_remotes: Option<LocalRemotesCallback>,
    diff_cache_ttl: Duration,
    // Lock ordering: persist_mu -> cache (cache is always a leaf lock).
    persist_mu: Mutex<()>,
    cache: Mutex<ManagerCache>,
}

impl GitForgeManager {
    /// Creates a new `GitForgeManager` backed by `store`, `transport`, and `notifier`.
    pub fn new(
        store: GitForgeStore,
        transport: Arc<dyn GitForgeHttpTransport>,
        notifier: Arc<dyn GitForgeNotifier>,
        local_remotes: Option<LocalRemotesCallback>,
    ) -> Self {
        Self {
            store,
            github: GitHubProvider::new(Arc::clone(&transport)),
            gitlab: GitLabProvider::new(transport),
            notifier,
            local_remotes,
            diff_cache_ttl: DEFAULT_DIFF_CACHE_TTL,
            persist_mu: Mutex::new(()),
            cache: Mutex::new(ManagerCache::default()),
        }
    }

    /// Returns total cached open PR/MR count across all currently watched repos
    /// (never double-counting `isContextParent` merged parents).
    pub fn open_pr_count(&self) -> usize {
        let Ok(repos) = self.store.list_watched_repos() else {
            return 0;
        };
        let guard = lock_unpoisoned(&self.cache);
        repos
            .iter()
            .map(|r| guard.open_prs.get(&r.id).map_or(0, Vec::len))
            .sum()
    }

    /// Returns client-safe metadata for all connected Git accounts (never includes PAT).
    pub fn list_accounts_public(&self) -> Vec<GitAccountPublic> {
        self.store.list_accounts_public().unwrap_or_default()
    }

    /// Internal backend-only lookup returning full [`GitAccountRecord`] (including PAT)
    /// for server-side operations such as Stage 5A Git clone with a saved account.
    pub fn get_account_record(&self, id: &str) -> Result<Option<GitAccountRecord>, GitForgeError> {
        self.store.get_account(id)
    }

    /// Returns all watched repositories with dynamic `open_pr_count` populated from memory.
    pub fn list_watched_repos(&self) -> Vec<WatchedRepo> {
        let mut repos = self.store.list_watched_repos().unwrap_or_default();
        let guard = lock_unpoisoned(&self.cache);
        for repo in &mut repos {
            repo.open_pr_count = guard.open_prs.get(&repo.id).map_or(0, Vec::len);
        }
        repos
    }

    /// Builds the combined snapshot embedded in `/api/state` and desktop UI sync.
    pub fn state_snapshot(&self) -> GitForgeStateSnapshot {
        let git_accounts = self.list_accounts_public();
        let watched_repos = self.list_watched_repos();
        let open_pr_count = watched_repos.iter().map(|r| r.open_pr_count).sum();
        GitForgeStateSnapshot {
            open_pr_count,
            git_accounts,
            watched_repos,
        }
    }

    /// Validates `base_url` and `token` upstream via `GET /user` before persisting the account.
    pub fn add_account(
        &self,
        provider: GitProvider,
        label: &str,
        base_url: &str,
        token: &str,
    ) -> Result<GitAccountPublic, GitForgeError> {
        let trimmed_token = token.trim();
        if trimmed_token.is_empty() {
            return Err(GitForgeError::InvalidInput("token is required".to_string()));
        }
        let (norm_base, norm_web) =
            normalize_git_base_url(provider, base_url).map_err(GitForgeError::InvalidInput)?;

        let mut acc = GitAccountRecord {
            id: generate_id("acc"),
            provider,
            label: label.trim().to_string(),
            base_url: norm_base,
            web_url: norm_web,
            username: String::new(),
            avatar_url: String::new(),
            token: trimmed_token.to_string(),
            last_error: String::new(),
            created_at: now_epoch_ms(),
        };

        let (username, avatar_url) = self
            .verify_account_upstream(&acc)
            .map_err(|e| e.scrub_secret(trimmed_token))?;

        acc.username = username.trim().to_string();
        acc.avatar_url = avatar_url.trim().to_string();
        if acc.label.is_empty() {
            acc.label = if !acc.username.is_empty() {
                acc.username.clone()
            } else {
                provider.display_name().to_string()
            };
        }

        let saved = {
            let _persist = lock_unpoisoned(&self.persist_mu);
            self.store
                .upsert_account(acc)
                .map_err(|e| e.scrub_secret(trimmed_token))?
        };
        self.notifier.on_state_changed();
        Ok(saved.to_public())
    }

    /// Updates an account's label and/or PAT, re-verifies upstream, and clears auth pause state.
    pub fn update_account(
        &self,
        id: &str,
        label: Option<&str>,
        token: Option<&str>,
    ) -> Result<GitAccountPublic, GitForgeError> {
        let clean_id = id.trim();
        let existing = self
            .store
            .get_account(clean_id)?
            .ok_or_else(|| GitForgeError::NotFound(format!("account '{clean_id}' not found")))?;

        let mut candidate = existing.clone();
        if let Some(raw_label) = label {
            let trimmed = raw_label.trim();
            if !trimmed.is_empty() {
                candidate.label = trimmed.to_string();
            }
        }
        let mut token_changed = false;
        if let Some(raw_token) = token {
            let trimmed = raw_token.trim();
            if !trimmed.is_empty() {
                candidate.token = trimmed.to_string();
                token_changed = true;
            }
        }

        let (username, avatar_url) = self
            .verify_account_upstream(&candidate)
            .map_err(|e| e.scrub_secret(&candidate.token))?;
        if !username.trim().is_empty() {
            candidate.username = username.trim().to_string();
        }
        candidate.avatar_url = avatar_url.trim().to_string();
        candidate.last_error.clear();

        let saved = {
            let _persist = lock_unpoisoned(&self.persist_mu);
            let Some(current) = self.store.get_account(&existing.id)? else {
                return Err(GitForgeError::NotFound(format!(
                    "account '{clean_id}' not found"
                )));
            };
            candidate.created_at = current.created_at;
            let saved = self
                .store
                .upsert_account(candidate.clone())
                .map_err(|e| e.scrub_secret(&candidate.token))?;

            let repo_ids: Vec<String> = if token_changed {
                self.store
                    .list_watched_repos()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|r| r.account_id == saved.id)
                    .map(|r| r.id)
                    .collect()
            } else {
                Vec::new()
            };

            let mut cache = lock_unpoisoned(&self.cache);
            cache.auth_failed.remove(&saved.id);
            cache.backoff_until.remove(&saved.id);
            for repo_id in repo_ids {
                cache.etags.remove(&repo_id);
            }
            saved
        };

        self.notifier.on_state_changed();
        Ok(saved.to_public())
    }

    /// Deletes a Git account and cascades removal to its watched repos and caches.
    pub fn delete_account(&self, id: &str) -> Result<(), GitForgeError> {
        let clean_id = id.trim();
        if self.store.get_account(clean_id)?.is_none() {
            return Err(GitForgeError::NotFound(format!(
                "account '{clean_id}' not found"
            )));
        }

        {
            let _persist = lock_unpoisoned(&self.persist_mu);
            let removed_repos = self.store.delete_account(clean_id)?;
            let mut cache = lock_unpoisoned(&self.cache);
            cache.auth_failed.remove(clean_id);
            cache.backoff_until.remove(clean_id);
            for repo_id in &removed_repos {
                clear_repo_cache_locked(&mut cache, repo_id);
            }
            cache.diff_cache.retain(|_, v| v.account_id != clean_id);
            cache
                .pr_summary_cache
                .retain(|_, v| v.account_id != clean_id);
        }

        self.notifier.on_state_changed();
        Ok(())
    }

    /// Lists remote repositories accessible by `account_id`, tagging watched status and local checkouts.
    pub fn list_remote_repos(
        &self,
        account_id: &str,
        query: &str,
    ) -> Result<Vec<RemoteRepoCandidate>, GitForgeError> {
        let clean_id = account_id.trim();
        let acc = self
            .store
            .get_account(clean_id)?
            .ok_or_else(|| GitForgeError::NotFound(format!("account '{clean_id}' not found")))?;

        let mut candidates = match acc.provider {
            GitProvider::Github => self.github.list_remote_repos(&acc, query),
            GitProvider::Gitlab => self.gitlab.list_remote_repos(&acc, query),
        }
        .map_err(|e| e.scrub_secret(&acc.token))?;

        let watched_names: HashSet<String> = self
            .store
            .list_watched_repos()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.account_id == acc.id)
            .map(|r| r.full_name.to_ascii_lowercase())
            .collect();

        let acc_host = extract_host_for_matching(&acc.web_url)
            .or_else(|| extract_host_for_matching(&acc.base_url))
            .unwrap_or_default();

        let local_by_repo: HashMap<String, String> = self
            .local_remotes
            .as_ref()
            .map(|cb| cb())
            .unwrap_or_default()
            .into_iter()
            .filter(|lr| hosts_match(&acc_host, &lr.host))
            .map(|lr| (lr.full_name.to_ascii_lowercase(), lr.project_name))
            .collect();

        for cand in &mut candidates {
            let lower = cand.full_name.to_ascii_lowercase();
            cand.already_watched = watched_names.contains(&lower);
            if let Some(local_name) = local_by_repo.get(&lower) {
                cand.local_project_name = local_name.clone();
            }
        }

        // Surface locally cloned repositories first while keeping upstream recency order.
        candidates.sort_by(|a, b| {
            let a_local = !a.local_project_name.is_empty();
            let b_local = !b.local_project_name.is_empty();
            b_local.cmp(&a_local)
        });
        Ok(candidates)
    }

    /// Lists namespaces (user, orgs, or groups) where `account_id` can create new repositories.
    pub fn list_account_namespaces(
        &self,
        account_id: &str,
    ) -> Result<Vec<GitNamespace>, GitForgeError> {
        let clean_id = account_id.trim();
        let acc = self
            .store
            .get_account(clean_id)?
            .ok_or_else(|| GitForgeError::NotFound(format!("account '{clean_id}' not found")))?;

        match acc.provider {
            GitProvider::Github => self.github.list_namespaces(&acc),
            GitProvider::Gitlab => self.gitlab.list_namespaces(&acc),
        }
        .map_err(|e| e.scrub_secret(&acc.token))
    }

    /// Creates a new remote repository on GitHub or GitLab and optionally watches it.
    pub fn create_remote_repo(
        &self,
        account_id: &str,
        input: &CreateRemoteRepoInput,
    ) -> Result<CreatedRemoteRepo, GitForgeError> {
        let clean_id = account_id.trim();
        let valid_name = validate_new_repo_name(&input.name)?;
        let acc = self
            .store
            .get_account(clean_id)?
            .ok_or_else(|| GitForgeError::NotFound(format!("account '{clean_id}' not found")))?;

        let mut normalized = input.clone();
        normalized.name = valid_name;
        normalized.description = input.description.trim().to_string();
        normalized.namespace = input.namespace.trim().to_string();

        let mut created = match acc.provider {
            GitProvider::Github => self.github.create_repo(&acc, &normalized),
            GitProvider::Gitlab => self.gitlab.create_repo(&acc, &normalized),
        }
        .map_err(|e| e.scrub_secret(&acc.token))?;

        if normalized.watch && !created.full_name.trim().is_empty() {
            created.watched_repo = self
                .add_watched_repo(&acc.id, &created.full_name, true)
                .ok();
        }
        self.notifier.on_state_changed();
        Ok(created)
    }

    /// Adds a watched repository under `account_id` and performs an initial silent poll
    /// (seeding `git_pr_seen` so existing PRs do not spam Web Push).
    pub fn add_watched_repo(
        &self,
        account_id: &str,
        full_name: &str,
        notify_new_pr: bool,
    ) -> Result<WatchedRepo, GitForgeError> {
        let clean_acc_id = account_id.trim();
        let clean_name = full_name.trim().trim_matches('/');
        if clean_acc_id.is_empty() || clean_name.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "accountId and fullName are required".to_string(),
            ));
        }

        let acc = self.store.get_account(clean_acc_id)?.ok_or_else(|| {
            GitForgeError::NotFound(format!("account '{clean_acc_id}' not found"))
        })?;

        let existing_repos = self.store.list_watched_repos()?;
        if let Some(mut dup) = existing_repos
            .into_iter()
            .find(|r| r.account_id == acc.id && r.full_name.eq_ignore_ascii_case(clean_name))
        {
            dup.open_pr_count = lock_unpoisoned(&self.cache)
                .open_prs
                .get(&dup.id)
                .map_or(0, Vec::len);
            return Ok(dup);
        }

        let web_url = if acc.web_url.trim().is_empty() {
            String::new()
        } else {
            format!("{}/{}", acc.web_url.trim_end_matches('/'), clean_name)
        };

        let repo = WatchedRepo {
            id: generate_id("repo"),
            account_id: acc.id.clone(),
            provider: acc.provider,
            full_name: clean_name.to_string(),
            default_branch: String::new(),
            web_url,
            notify_new_pr,
            open_pr_count: 0,
            created_at: now_epoch_ms(),
        };

        let mut saved = {
            let _persist = lock_unpoisoned(&self.persist_mu);
            self.store.upsert_watched_repo(repo)?
        };

        // Best-effort initial silent poll to seed `open_prs` and `git_pr_seen` without Web Push spam.
        let _ = self.poll_repo(&saved, true);
        saved.open_pr_count = lock_unpoisoned(&self.cache)
            .open_prs
            .get(&saved.id)
            .map_or(0, Vec::len);
        self.notifier.on_state_changed();
        Ok(saved)
    }

    /// Updates notification preference (`notify_new_pr`) for a watched repository.
    pub fn update_watched_repo(
        &self,
        repo_id: &str,
        notify_new_pr: bool,
    ) -> Result<WatchedRepo, GitForgeError> {
        let clean_id = repo_id.trim();
        let mut updated = {
            let _persist = lock_unpoisoned(&self.persist_mu);
            let mut repo = self.store.get_watched_repo(clean_id)?.ok_or_else(|| {
                GitForgeError::NotFound(format!("watched repo '{clean_id}' not found"))
            })?;
            repo.notify_new_pr = notify_new_pr;
            self.store.upsert_watched_repo(repo)?
        };
        updated.open_pr_count = lock_unpoisoned(&self.cache)
            .open_prs
            .get(&updated.id)
            .map_or(0, Vec::len);
        self.notifier.on_state_changed();
        Ok(updated)
    }

    /// Removes a watched repository and purges its cached PRs, ETags, and diffs.
    pub fn delete_watched_repo(&self, repo_id: &str) -> Result<(), GitForgeError> {
        let clean_id = repo_id.trim();
        if self.store.get_watched_repo(clean_id)?.is_none() {
            return Err(GitForgeError::NotFound(format!(
                "watched repo '{clean_id}' not found"
            )));
        }
        {
            let _persist = lock_unpoisoned(&self.persist_mu);
            self.store.delete_watched_repo(clean_id)?;
            let mut cache = lock_unpoisoned(&self.cache);
            clear_repo_cache_locked(&mut cache, clean_id);
        }
        self.notifier.on_state_changed();
        Ok(())
    }

    /// Polls all watched repositories sequentially using conditional ETags (when `bypass_etag == false`).
    pub fn poll_all(&self, bypass_etag: bool) {
        let _ = self.poll_all_with_errors(bypass_etag);
    }

    /// Polls all watched repositories sequentially and returns any `(repo_id, error)` pairs
    /// encountered without aborting remaining repositories.
    pub fn poll_all_with_errors(&self, bypass_etag: bool) -> Vec<(String, GitForgeError)> {
        let Ok(repos) = self.store.list_watched_repos() else {
            return Vec::new();
        };
        let mut errors = Vec::new();
        for repo in repos {
            if let Err(err) = self.poll_repo(&repo, bypass_etag) {
                errors.push((repo.id, err));
            }
        }
        errors
    }

    /// Polls one watched repository, updating cache, `git_pr_seen`, error/backoff state, and Web Push.
    pub fn poll_repo(&self, repo: &WatchedRepo, bypass_etag: bool) -> Result<bool, GitForgeError> {
        let poll_lock = {
            let mut cache = lock_unpoisoned(&self.cache);
            cache
                .repo_poll_locks
                .entry(repo.id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _repo_guard = lock_unpoisoned(&poll_lock);

        let Some(acc) = self.store.get_account(&repo.account_id)? else {
            return Ok(false);
        };

        let etag = {
            let cache = lock_unpoisoned(&self.cache);
            if cache.auth_failed.contains(&acc.id) {
                return Err(GitForgeError::Unauthorized(format!(
                    "account '{}' requires re-authentication",
                    acc.label
                )));
            }
            if let Some(&until) = cache.backoff_until.get(&acc.id)
                && Instant::now() < until
            {
                let rem = until
                    .saturating_duration_since(Instant::now())
                    .as_secs()
                    .max(1);
                return Err(GitForgeError::RateLimited {
                    retry_after_secs: rem,
                    message: "upstream rate limit backoff active".to_string(),
                });
            }
            if bypass_etag {
                String::new()
            } else {
                cache.etags.get(&repo.id).cloned().unwrap_or_default()
            }
        };

        let result = match acc.provider {
            GitProvider::Github => self.github.list_open_prs(&acc, repo, &etag),
            GitProvider::Gitlab => self.gitlab.list_open_prs(&acc, repo, &etag),
        };

        let open_res = match result {
            Ok(res) => res,
            Err(err) => {
                let scrubbed = err.scrub_secret(&acc.token);
                if scrubbed.is_unauthorized() {
                    let changed = {
                        let _persist = lock_unpoisoned(&self.persist_mu);
                        let mut error_changed = false;
                        if let Ok(Some(mut latest)) = self.store.get_account(&acc.id) {
                            let next_err = scrubbed.to_string();
                            if latest.last_error != next_err {
                                latest.last_error = next_err;
                                let _ = self.store.upsert_account(latest);
                                error_changed = true;
                            }
                        }
                        let newly_marked = lock_unpoisoned(&self.cache)
                            .auth_failed
                            .insert(acc.id.clone());
                        error_changed || newly_marked
                    };
                    if changed {
                        self.notifier.on_state_changed();
                    }
                } else if let Some(secs) = scrubbed.rate_limit_retry_after_secs() {
                    let wait = Duration::from_secs(secs.max(DEFAULT_RATE_LIMIT_BACKOFF.as_secs()));
                    lock_unpoisoned(&self.cache)
                        .backoff_until
                        .insert(acc.id.clone(), Instant::now() + wait);
                }
                return Err(scrubbed);
            }
        };

        if open_res.not_modified {
            if !open_res.etag.is_empty() {
                lock_unpoisoned(&self.cache)
                    .etags
                    .insert(repo.id.clone(), open_res.etag);
            }
            return Ok(false);
        }

        // Clear any stale `last_error` on successful fetch.
        let mut state_changed = false;
        if !acc.last_error.is_empty() {
            let _persist = lock_unpoisoned(&self.persist_mu);
            if let Ok(Some(mut latest)) = self.store.get_account(&acc.id)
                && !latest.last_error.is_empty()
            {
                latest.last_error.clear();
                let _ = self.store.upsert_account(latest);
                state_changed = true;
            }
        }

        let alerts = {
            let _persist = lock_unpoisoned(&self.persist_mu);
            // Verify repo still exists before committing cache/seen updates.
            if self.store.get_watched_repo(&repo.id)?.is_none() {
                return Ok(false);
            }
            let prev_seen = self.store.get_seen_prs(&repo.id)?;
            let is_initial_seed = prev_seen.is_empty();
            let mut next_seen = prev_seen.clone();
            let now_ms = now_epoch_ms();
            let mut alerts_to_send = Vec::new();

            for pr in &open_res.prs {
                let prev = prev_seen.get(&pr.number);
                let should_notify = !is_initial_seed
                    && repo.notify_new_pr
                    && !pr.draft
                    && match prev {
                        None => true,
                        Some(st) => !st.notified_ready,
                    };
                if should_notify {
                    alerts_to_send.push(build_new_pr_push_alert(repo, pr));
                }
                next_seen.insert(
                    pr.number,
                    SeenPRState {
                        notified_ready: !pr.draft || prev.is_some_and(|s| s.notified_ready),
                        last_draft: pr.draft,
                        seen_at: prev.map_or(now_ms, |s| s.seen_at),
                    },
                );
            }

            // Retain seen entries for open PRs + recent entries up to 200 items.
            let _ = self.store.save_seen_prs(&repo.id, &next_seen);

            let mut cache = lock_unpoisoned(&self.cache);
            if !open_res.etag.is_empty() {
                cache.etags.insert(repo.id.clone(), open_res.etag);
            }
            for item in &open_res.prs {
                cache_pr_summary_locked(&mut cache, &repo.id, &acc.id, item);
            }
            let list_changed = cache.open_prs.get(&repo.id) != Some(&open_res.prs);
            if list_changed {
                state_changed = true;
            }
            cache.open_prs.insert(repo.id.clone(), open_res.prs);
            alerts_to_send
        };

        let has_alerts = !alerts.is_empty();
        for alert in alerts {
            self.notifier.on_push(alert);
        }
        if state_changed || has_alerts {
            self.notifier.on_state_changed();
        }
        Ok(true)
    }

    /// Lists PRs/MRs filtered by `repo_id` (optional) and `state` (`"open"` | `"merged"` | `"all"`),
    /// assembling cherry-pick parent-child groups consistently across all tabs.
    pub fn list_prs(
        &self,
        repo_id: Option<&str>,
        state: &str,
        refresh: bool,
    ) -> Result<Vec<PullRequestSummary>, GitForgeError> {
        let norm_state = {
            let t = state.trim().to_ascii_lowercase();
            if t.is_empty() { "open".to_string() } else { t }
        };
        match norm_state.as_str() {
            "open" => {
                let open_list = self.list_open_prs_raw(repo_id, refresh)?;
                Ok(self.assemble_grouped_prs(repo_id, "open", open_list, Vec::new()))
            }
            "merged" => {
                let merged_list = self.list_merged_prs_raw(repo_id, refresh)?;
                Ok(self.assemble_grouped_prs(repo_id, "merged", Vec::new(), merged_list))
            }
            "all" => {
                let open_list = self.list_open_prs_raw(repo_id, refresh)?;
                match self.list_merged_prs_raw(repo_id, refresh) {
                    Ok(merged_list) => {
                        Ok(self.assemble_grouped_prs(repo_id, "all", open_list, merged_list))
                    }
                    Err(err) => {
                        if repo_id.is_some_and(|r| !r.trim().is_empty()) {
                            Err(err)
                        } else {
                            Ok(self.assemble_grouped_prs(repo_id, "all", open_list, Vec::new()))
                        }
                    }
                }
            }
            other => Err(GitForgeError::InvalidInput(format!(
                "invalid pull request state '{other}' (expected open, merged, or all)"
            ))),
        }
    }

    /// Fetches fresh on-demand PR/MR detail, populates the file diff cache, and enriches cherry-pick lineage.
    pub fn get_pr_detail(
        &self,
        repo_id: &str,
        number: i64,
    ) -> Result<PullRequestDetail, GitForgeError> {
        let (acc, repo) = self.resolve_account_and_repo(repo_id)?;
        let bundle = self.fetch_pr_detail_bundle(&acc, &repo, number)?;

        {
            let mut cache = lock_unpoisoned(&self.cache);
            cache.diff_cache.insert(
                make_pr_key(&repo.id, number),
                CachedPRDiffs {
                    repo_id: repo.id.clone(),
                    account_id: acc.id.clone(),
                    expires_at: Instant::now() + self.diff_cache_ttl,
                    files: bundle.file_patches,
                },
            );
            cache_pr_summary_locked(&mut cache, &repo.id, &acc.id, &bundle.detail.summary);
        }

        let mut detail = bundle.detail;
        self.enrich_pr_detail_lineage(&repo, &mut detail);
        Ok(detail)
    }

    /// Returns the parsed unified diff for a single file inside a PR/MR (cached for 30s).
    pub fn get_pr_file_diff(
        &self,
        repo_id: &str,
        number: i64,
        rel_path: &str,
    ) -> Result<SessionFileDiff, GitForgeError> {
        let clean_path = rel_path.trim();
        if clean_path.is_empty() {
            return Err(GitForgeError::InvalidInput("path is required".to_string()));
        }
        let key = make_pr_key(repo_id.trim(), number);
        {
            let cache = lock_unpoisoned(&self.cache);
            if let Some(entry) = cache.diff_cache.get(&key)
                && Instant::now() <= entry.expires_at
                && let Some(file_diff) = entry.files.get(clean_path)
            {
                return Ok(file_diff.clone());
            }
        }

        // Cache miss or expired: reload detail bundle once.
        let (acc, repo) = self.resolve_account_and_repo(repo_id)?;
        let bundle = self.fetch_pr_detail_bundle(&acc, &repo, number)?;
        let found = bundle.file_patches.get(clean_path).cloned();

        {
            let mut cache = lock_unpoisoned(&self.cache);
            cache.diff_cache.insert(
                make_pr_key(&repo.id, number),
                CachedPRDiffs {
                    repo_id: repo.id.clone(),
                    account_id: acc.id.clone(),
                    expires_at: Instant::now() + self.diff_cache_ttl,
                    files: bundle.file_patches,
                },
            );
        }

        found.ok_or_else(|| {
            GitForgeError::NotFound(format!("file '{clean_path}' not found in PR #{number}"))
        })
    }

    /// Posts a general PR/MR discussion comment.
    pub fn comment_pr(&self, repo_id: &str, number: i64, body: &str) -> Result<(), GitForgeError> {
        let (acc, repo) = self.resolve_account_and_repo(repo_id)?;
        match acc.provider {
            GitProvider::Github => self.github.post_comment(&acc, &repo, number, body),
            GitProvider::Gitlab => self.gitlab.post_comment(&acc, &repo, number, body),
        }
        .map_err(|e| e.scrub_secret(&acc.token))
    }

    /// Submits a PR/MR review (`approve`, `request_changes`, or `comment`).
    pub fn review_pr(
        &self,
        repo_id: &str,
        number: i64,
        input: &PRReviewInput,
    ) -> Result<(), GitForgeError> {
        let (acc, repo) = self.resolve_account_and_repo(repo_id)?;
        match acc.provider {
            GitProvider::Github => self
                .github
                .submit_review(&acc, &repo, number, input)
                .map(|_| ()),
            GitProvider::Gitlab => self
                .gitlab
                .submit_review(&acc, &repo, number, input)
                .map(|_| ()),
        }
        .map_err(|e| e.scrub_secret(&acc.token))
    }

    /// Opens a new Pull Request (GitHub) or Merge Request (GitLab), clears stale open PR caches
    /// for that repository, and notifies subscribers.
    pub fn create_pr(
        &self,
        repo_id: &str,
        input: &PRCreateInput,
    ) -> Result<PRCreateResult, GitForgeError> {
        let title = input.title.trim();
        let head = input.head_branch.trim();
        let base = input.base_branch.trim();
        if title.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "pull request title is required".to_string(),
            ));
        }
        if head.is_empty() || base.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "head and base branches are required".to_string(),
            ));
        }
        if head == base {
            return Err(GitForgeError::InvalidInput(
                "head and base branches must be different".to_string(),
            ));
        }
        let (acc, repo) = self.resolve_account_and_repo(repo_id)?;
        let res = match acc.provider {
            GitProvider::Github => self.github.create_pr(&acc, &repo, input),
            GitProvider::Gitlab => self.gitlab.create_pr(&acc, &repo, input),
        }
        .map_err(|e| e.scrub_secret(&acc.token))?;

        {
            let mut cache = lock_unpoisoned(&self.cache);
            cache.open_prs.remove(&repo.id);
            cache.etags.remove(&repo.id);
        }
        self.notifier.on_state_changed();
        Ok(res)
    }

    /// Merges a PR/MR, purges stale open/merged caches for that repo, and notifies subscribers.
    pub fn merge_pr(
        &self,
        repo_id: &str,
        number: i64,
        input: &PRMergeInput,
    ) -> Result<PRMergeResult, GitForgeError> {
        let (acc, repo) = self.resolve_account_and_repo(repo_id)?;
        let res = match acc.provider {
            GitProvider::Github => self.github.merge_pr(&acc, &repo, number, input),
            GitProvider::Gitlab => self.gitlab.merge_pr(&acc, &repo, number, input),
        }
        .map_err(|e| e.scrub_secret(&acc.token))?;

        if res.merged {
            {
                let mut cache = lock_unpoisoned(&self.cache);
                if let Some(list) = cache.open_prs.get_mut(&repo.id) {
                    list.retain(|pr| pr.number != number);
                }
                cache.merged_prs.remove(&repo.id);
                cache.etags.remove(&repo.id);
                cache.diff_cache.remove(&make_pr_key(&repo.id, number));
                cache
                    .pr_summary_cache
                    .remove(&make_pr_key(&repo.id, number));
            }
            self.notifier.on_state_changed();
        }
        Ok(res)
    }

    /// Lists branches for a watched repository (currently GitLab only).
    pub fn list_repo_branches(
        &self,
        repo_id: &str,
        query: &str,
    ) -> Result<Vec<RepoBranch>, GitForgeError> {
        let (acc, repo) = self.resolve_account_and_repo(repo_id)?;
        match acc.provider {
            GitProvider::Gitlab => self
                .gitlab
                .list_branches(&acc, &repo, query)
                .map_err(|e| e.scrub_secret(&acc.token)),
            GitProvider::Github => Err(GitForgeError::NotSupported(
                "provider does not support listing branches".to_string(),
            )),
        }
    }

    /// Cherry-picks a merged GitLab MR onto a target branch, persisting the parent-child link
    /// and refreshing open MRs when a new cherry-pick MR is created.
    pub fn cherry_pick_pr(
        &self,
        repo_id: &str,
        number: i64,
        input: &PRCherryPickInput,
    ) -> Result<PRCherryPickResult, GitForgeError> {
        let (acc, repo) = self.resolve_account_and_repo(repo_id)?;
        let res = match acc.provider {
            GitProvider::Gitlab => self
                .gitlab
                .cherry_pick_pr(&acc, &repo, number, input)
                .map_err(|e| e.scrub_secret(&acc.token))?,
            GitProvider::Github => {
                return Err(GitForgeError::NotSupported(
                    "provider does not support cherry-pick".to_string(),
                ));
            }
        };

        if res.merge_request_number > 0 {
            {
                let _persist = lock_unpoisoned(&self.persist_mu);
                let _ = self.store.upsert_pr_cherry_pick_link(
                    &repo.id,
                    PRCherryPickLink {
                        parent_number: number,
                        child_number: res.merge_request_number,
                        target_branch: res.target_branch.clone(),
                        commit_sha: res.commit_sha.clone(),
                        created_at: now_epoch_ms(),
                    },
                );
            }
            let _ = self.poll_repo(&repo, true);
            self.notifier.on_state_changed();
        }

        Ok(res)
    }

    fn verify_account_upstream(
        &self,
        acc: &GitAccountRecord,
    ) -> Result<(String, String), GitForgeError> {
        match acc.provider {
            GitProvider::Github => self.github.verify_account(acc),
            GitProvider::Gitlab => self.gitlab.verify_account(acc),
        }
    }

    fn resolve_account_and_repo(
        &self,
        repo_id: &str,
    ) -> Result<(GitAccountRecord, WatchedRepo), GitForgeError> {
        let clean = repo_id.trim();
        let repo = self
            .store
            .get_watched_repo(clean)?
            .ok_or_else(|| GitForgeError::NotFound(format!("watched repo '{clean}' not found")))?;
        let acc = self.store.get_account(&repo.account_id)?.ok_or_else(|| {
            GitForgeError::NotFound(format!("account '{}' not found", repo.account_id))
        })?;
        Ok((acc, repo))
    }

    fn fetch_pr_detail_bundle(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
    ) -> Result<PRDetailBundle, GitForgeError> {
        match acc.provider {
            GitProvider::Github => self.github.get_pr_detail(acc, repo, number),
            GitProvider::Gitlab => self.gitlab.get_pr_detail(acc, repo, number),
        }
        .map_err(|e| e.scrub_secret(&acc.token))
    }

    fn list_open_prs_raw(
        &self,
        repo_id: Option<&str>,
        refresh: bool,
    ) -> Result<Vec<PullRequestSummary>, GitForgeError> {
        if let Some(clean_id) = repo_id.map(str::trim).filter(|s| !s.is_empty()) {
            let repo = self.store.get_watched_repo(clean_id)?.ok_or_else(|| {
                GitForgeError::NotFound(format!("watched repo '{clean_id}' not found"))
            })?;
            if refresh {
                let _ = self.poll_repo(&repo, true)?;
            }
            let guard = lock_unpoisoned(&self.cache);
            let mut out = guard.open_prs.get(&repo.id).cloned().unwrap_or_default();
            sort_pr_summaries(&mut out);
            return Ok(out);
        }

        let mut poll_errors = if refresh {
            self.poll_all_with_errors(true)
        } else {
            Vec::new()
        };

        let repos = self.store.list_watched_repos()?;
        let guard = lock_unpoisoned(&self.cache);
        let mut out = Vec::new();
        for repo in repos {
            if let Some(items) = guard.open_prs.get(&repo.id) {
                out.extend(items.iter().cloned());
            }
        }
        drop(guard);
        if out.is_empty() && !poll_errors.is_empty() {
            return Err(poll_errors.remove(0).1);
        }
        sort_pr_summaries(&mut out);
        Ok(out)
    }

    fn list_merged_prs_raw(
        &self,
        repo_id: Option<&str>,
        refresh: bool,
    ) -> Result<Vec<PullRequestSummary>, GitForgeError> {
        let single_repo = repo_id.map(str::trim).filter(|s| !s.is_empty());
        let repos = if let Some(rid) = single_repo {
            let repo = self.store.get_watched_repo(rid)?.ok_or_else(|| {
                GitForgeError::NotFound(format!("watched repo '{rid}' not found"))
            })?;
            vec![repo]
        } else {
            self.store.list_watched_repos()?
        };

        let mut out = Vec::new();
        let mut first_err: Option<GitForgeError> = None;

        for repo in repos {
            if !refresh {
                let guard = lock_unpoisoned(&self.cache);
                if let Some(cached) = guard.merged_prs.get(&repo.id)
                    && Instant::now() <= cached.expires_at
                {
                    out.extend(cached.prs.iter().cloned());
                    continue;
                }
            }

            let Some(acc) = self.store.get_account(&repo.account_id)? else {
                continue;
            };
            let fetched = match acc.provider {
                GitProvider::Github => self.github.list_merged_prs(&acc, &repo),
                GitProvider::Gitlab => self.gitlab.list_merged_prs(&acc, &repo),
            };

            match fetched {
                Ok(items) => {
                    let mut guard = lock_unpoisoned(&self.cache);
                    for item in &items {
                        cache_pr_summary_locked(&mut guard, &repo.id, &acc.id, item);
                    }
                    guard.merged_prs.insert(
                        repo.id.clone(),
                        CachedMergedPRs {
                            prs: items.clone(),
                            expires_at: Instant::now() + DEFAULT_MERGED_CACHE_TTL,
                        },
                    );
                    out.extend(items);
                }
                Err(err) => {
                    let scrubbed = err.scrub_secret(&acc.token);
                    if single_repo.is_some() {
                        return Err(scrubbed);
                    }
                    if first_err.is_none() {
                        first_err = Some(scrubbed);
                    }
                    // Retain stale cache if available on transient failure.
                    let guard = lock_unpoisoned(&self.cache);
                    if let Some(cached) = guard.merged_prs.get(&repo.id) {
                        out.extend(cached.prs.iter().cloned());
                    }
                }
            }
        }

        if out.is_empty()
            && let Some(err) = first_err
        {
            return Err(err);
        }
        sort_pr_summaries(&mut out);
        Ok(out)
    }

    fn resolve_pr_summary(&self, repo: &WatchedRepo, number: i64) -> Option<PullRequestSummary> {
        if number <= 0 {
            return None;
        }
        let key = make_pr_key(&repo.id, number);
        {
            let guard = lock_unpoisoned(&self.cache);
            if let Some(items) = guard.open_prs.get(&repo.id)
                && let Some(found) = items.iter().find(|p| p.number == number)
            {
                return Some(strip_nested_pr_fields(found.clone()));
            }
            if let Some(entry) = guard.merged_prs.get(&repo.id)
                && let Some(found) = entry.prs.iter().find(|p| p.number == number)
            {
                return Some(strip_nested_pr_fields(found.clone()));
            }
            if let Some(cached) = guard.pr_summary_cache.get(&key)
                && Instant::now() <= cached.expires_at
            {
                return Some(strip_nested_pr_fields(cached.summary.clone()));
            }
        }

        let acc = self.store.get_account(&repo.account_id).ok()??;
        let fetched = match acc.provider {
            GitProvider::Github => self.github.get_pr_summary(&acc, repo, number),
            GitProvider::Gitlab => self.gitlab.get_pr_summary(&acc, repo, number),
        }
        .ok()?;
        if fetched.number <= 0 {
            return None;
        }
        let clean = strip_nested_pr_fields(fetched);
        {
            let mut guard = lock_unpoisoned(&self.cache);
            cache_pr_summary_locked(&mut guard, &repo.id, &acc.id, &clean);
        }
        Some(clean)
    }

    fn assemble_grouped_prs(
        &self,
        repo_id: Option<&str>,
        state: &str,
        open_input: Vec<PullRequestSummary>,
        merged_input: Vec<PullRequestSummary>,
    ) -> Vec<PullRequestSummary> {
        let repos = if let Some(rid) = repo_id.map(str::trim).filter(|s| !s.is_empty()) {
            match self.store.get_watched_repo(rid) {
                Ok(Some(r)) => vec![r],
                _ => return Vec::new(),
            }
        } else {
            self.store.list_watched_repos().unwrap_or_default()
        };
        if repos.is_empty() {
            return Vec::new();
        }

        let mut open_by_repo: HashMap<String, Vec<PullRequestSummary>> = HashMap::new();
        for pr in open_input {
            open_by_repo
                .entry(pr.watched_repo_id.clone())
                .or_default()
                .push(strip_nested_pr_fields(pr));
        }
        let mut merged_by_repo: HashMap<String, Vec<PullRequestSummary>> = HashMap::new();
        for pr in merged_input {
            merged_by_repo
                .entry(pr.watched_repo_id.clone())
                .or_default()
                .push(strip_nested_pr_fields(pr));
        }

        // Fill complementary cached lists without triggering upstream fetches.
        {
            let guard = lock_unpoisoned(&self.cache);
            for repo in &repos {
                if state != "open"
                    && !open_by_repo.contains_key(&repo.id)
                    && let Some(cached) = guard.open_prs.get(&repo.id)
                {
                    open_by_repo.insert(
                        repo.id.clone(),
                        cached.iter().cloned().map(strip_nested_pr_fields).collect(),
                    );
                }
                if state == "open"
                    && let Some(cached) = guard.merged_prs.get(&repo.id)
                {
                    merged_by_repo.insert(
                        repo.id.clone(),
                        cached
                            .prs
                            .iter()
                            .cloned()
                            .map(strip_nested_pr_fields)
                            .collect(),
                    );
                }
            }
        }

        let mut out = Vec::new();
        let mut missing_parent_lookups = 0_usize;

        for repo in repos {
            let persisted_links = self
                .store
                .get_pr_cherry_pick_links(&repo.id)
                .unwrap_or_default();

            let mut known_by_num: HashMap<i64, PullRequestSummary> = HashMap::new();
            let mut open_nums: HashSet<i64> = HashSet::new();
            let mut merged_nums: HashSet<i64> = HashSet::new();

            if let Some(items) = merged_by_repo.get(&repo.id) {
                for pr in items {
                    merged_nums.insert(pr.number);
                    known_by_num.insert(pr.number, pr.clone());
                }
            }
            if let Some(items) = open_by_repo.get(&repo.id) {
                for pr in items {
                    open_nums.insert(pr.number);
                    known_by_num.insert(pr.number, pr.clone());
                }
            }

            let direct_parent = build_repo_parent_links(&known_by_num, &persisted_links);

            // Resolve missing older merged parents for open children (bounded to 10 lookups).
            let mut missing_nums: Vec<i64> = Vec::new();
            for &num in known_by_num.keys() {
                let root = resolve_root_parent_number(num, &direct_parent);
                if root > 0 && !known_by_num.contains_key(&root) && !missing_nums.contains(&root) {
                    missing_nums.push(root);
                }
            }
            for parent_num in missing_nums {
                if missing_parent_lookups >= MAX_MISSING_PARENT_LOOKUPS {
                    break;
                }
                missing_parent_lookups += 1;
                if let Some(parent_summary) = self.resolve_pr_summary(&repo, parent_num) {
                    known_by_num.insert(parent_num, parent_summary);
                }
            }

            // Recompute parent links if newly fetched parents have their own parent info.
            let direct_parent = build_repo_parent_links(&known_by_num, &persisted_links);
            let mut children_by_root: HashMap<i64, Vec<PullRequestSummary>> = HashMap::new();
            let mut nested_child_nums: HashSet<i64> = HashSet::new();

            for (&num, pr) in &known_by_num {
                let root = resolve_root_parent_number(num, &direct_parent);
                if root <= 0 || !known_by_num.contains_key(&root) {
                    continue;
                }
                let include_child = match state {
                    "open" => open_nums.contains(&num),
                    "merged" => open_nums.contains(&num) || merged_nums.contains(&num),
                    _ => true,
                };
                if include_child {
                    let mut child = pr.clone();
                    child.cherry_pick_of_number = root;
                    children_by_root.entry(root).or_default().push(child);
                    nested_child_nums.insert(num);
                }
            }

            for children in children_by_root.values_mut() {
                sort_child_pr_summaries(children);
            }

            let mut emitted_parents: HashSet<i64> = HashSet::new();
            match state {
                "open" => {
                    for &num in &open_nums {
                        if nested_child_nums.contains(&num) {
                            continue;
                        }
                        if let Some(mut item) = known_by_num.get(&num).cloned() {
                            if let Some(children) = children_by_root.remove(&num) {
                                item.cherry_picks = children;
                            }
                            emitted_parents.insert(num);
                            out.push(item);
                        }
                    }
                    // Surface merged/closed parents as subdued context headers if they have open children.
                    for (root_num, children) in children_by_root {
                        if emitted_parents.contains(&root_num) || children.is_empty() {
                            continue;
                        }
                        if let Some(mut parent) = known_by_num.get(&root_num).cloned() {
                            parent.is_context_parent = !parent.state.eq_ignore_ascii_case("open");
                            parent.cherry_picks = children;
                            out.push(parent);
                        }
                    }
                }
                "merged" => {
                    for &num in &merged_nums {
                        if nested_child_nums.contains(&num) {
                            continue;
                        }
                        if let Some(mut item) = known_by_num.get(&num).cloned() {
                            if let Some(children) = children_by_root.remove(&num) {
                                item.cherry_picks = children;
                            }
                            out.push(item);
                        }
                    }
                }
                _ => {
                    // "all"
                    let mut all_top_nums: Vec<i64> = known_by_num
                        .keys()
                        .copied()
                        .filter(|num| !nested_child_nums.contains(num))
                        .collect();
                    all_top_nums.sort_unstable();
                    for num in all_top_nums {
                        if let Some(mut item) = known_by_num.get(&num).cloned() {
                            if let Some(children) = children_by_root.remove(&num) {
                                item.cherry_picks = children;
                            }
                            out.push(item);
                        }
                    }
                }
            }
        }

        sort_pr_summaries(&mut out);
        out
    }

    fn enrich_pr_detail_lineage(&self, repo: &WatchedRepo, detail: &mut PullRequestDetail) {
        let persisted_links = self
            .store
            .get_pr_cherry_pick_links(&repo.id)
            .unwrap_or_default();

        let mut known_by_num: HashMap<i64, PullRequestSummary> = HashMap::new();
        {
            let guard = lock_unpoisoned(&self.cache);
            if let Some(items) = guard.open_prs.get(&repo.id) {
                for pr in items {
                    known_by_num.insert(pr.number, strip_nested_pr_fields(pr.clone()));
                }
            }
            if let Some(entry) = guard.merged_prs.get(&repo.id) {
                for pr in &entry.prs {
                    known_by_num
                        .entry(pr.number)
                        .or_insert_with(|| strip_nested_pr_fields(pr.clone()));
                }
            }
        }
        known_by_num.insert(
            detail.summary.number,
            strip_nested_pr_fields(detail.summary.clone()),
        );

        let direct_parent = build_repo_parent_links(&known_by_num, &persisted_links);
        let root_parent = resolve_root_parent_number(detail.summary.number, &direct_parent);

        if root_parent > 0 {
            detail.summary.cherry_pick_of_number = root_parent;
            if let Some(parent_summary) = known_by_num
                .get(&root_parent)
                .cloned()
                .or_else(|| self.resolve_pr_summary(repo, root_parent))
            {
                detail.parent_pr = Some(Box::new(parent_summary));
            }
            let mut siblings = Vec::new();
            for (&num, pr) in &known_by_num {
                if num == detail.summary.number || num == root_parent {
                    continue;
                }
                if resolve_root_parent_number(num, &direct_parent) == root_parent {
                    let mut sib = pr.clone();
                    sib.cherry_pick_of_number = root_parent;
                    siblings.push(sib);
                }
            }
            sort_child_pr_summaries(&mut siblings);
            detail.sibling_cherry_picks = siblings;
        } else {
            // Current PR may be a parent with known cherry-pick children.
            let mut children = Vec::new();
            for (&num, pr) in &known_by_num {
                if num == detail.summary.number {
                    continue;
                }
                if resolve_root_parent_number(num, &direct_parent) == detail.summary.number {
                    let mut ch = pr.clone();
                    ch.cherry_pick_of_number = detail.summary.number;
                    children.push(ch);
                }
            }
            // Also resolve persisted child numbers not currently in open/merged cache (capped at 5).
            let mut extra_lookups = 0_usize;
            for (&child_num, link) in &persisted_links {
                if extra_lookups >= 5 {
                    break;
                }
                if link.parent_number == detail.summary.number
                    && !children.iter().any(|c| c.number == child_num)
                {
                    extra_lookups += 1;
                    if let Some(mut ch) = self.resolve_pr_summary(repo, child_num) {
                        ch.cherry_pick_of_number = detail.summary.number;
                        children.push(ch);
                    }
                }
            }
            sort_child_pr_summaries(&mut children);
            detail.summary.cherry_picks = children;
        }
    }
}

fn build_new_pr_push_alert(repo: &WatchedRepo, pr: &PullRequestSummary) -> GitForgePushAlert {
    let kind_label = match repo.provider {
        GitProvider::Github => "PR",
        GitProvider::Gitlab => "MR",
    };
    let num_prefix = match repo.provider {
        GitProvider::Github => "#",
        GitProvider::Gitlab => "!",
    };
    let title = format!(
        "New {kind_label} {num_prefix}{} · {}",
        pr.number, repo.full_name
    );
    let body = if pr.author.trim().is_empty() {
        pr.title.clone()
    } else {
        format!("{}: {}", pr.author, pr.title)
    };
    GitForgePushAlert {
        title,
        body,
        tag: format!("git-pr-{}-{}", repo.id, pr.number),
        url: format!("/#/prs/{}/{}", repo.id, pr.number),
        kind: "git_pr".to_string(),
        repo_id: repo.id.clone(),
        repo_full_name: repo.full_name.clone(),
        pr_number: pr.number,
        pr_title: pr.title.clone(),
        author: pr.author.clone(),
    }
}

fn cache_pr_summary_locked(
    cache: &mut ManagerCache,
    repo_id: &str,
    account_id: &str,
    summary: &PullRequestSummary,
) {
    if repo_id.is_empty() || summary.number <= 0 {
        return;
    }
    let clean = strip_nested_pr_fields(summary.clone());
    let ttl = if clean.state.eq_ignore_ascii_case("open") {
        DEFAULT_OPEN_SUMMARY_CACHE_TTL
    } else {
        DEFAULT_CLOSED_SUMMARY_CACHE_TTL
    };
    cache.pr_summary_cache.insert(
        make_pr_key(repo_id, clean.number),
        CachedPRSummary {
            repo_id: repo_id.to_string(),
            account_id: account_id.to_string(),
            summary: clean,
            expires_at: Instant::now() + ttl,
        },
    );
}

fn clear_repo_cache_locked(cache: &mut ManagerCache, repo_id: &str) {
    cache.open_prs.remove(repo_id);
    cache.merged_prs.remove(repo_id);
    cache.etags.remove(repo_id);
    cache.repo_poll_locks.remove(repo_id);
    cache.diff_cache.retain(|_, v| v.repo_id != repo_id);
    cache.pr_summary_cache.retain(|_, v| v.repo_id != repo_id);
}

fn make_pr_key(repo_id: &str, number: i64) -> String {
    format!("{repo_id}#{number}")
}

fn extract_host_for_matching(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some(match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

fn strip_host_port(host: &str) -> &str {
    host.split(':').next().unwrap_or(host)
}

fn hosts_match(account_host: &str, remote_host: &str) -> bool {
    if account_host.is_empty() || remote_host.is_empty() {
        return false;
    }
    if account_host.eq_ignore_ascii_case(remote_host) {
        return true;
    }
    strip_host_port(account_host).eq_ignore_ascii_case(strip_host_port(remote_host))
}

fn generate_id(prefix: &str) -> String {
    let mut bytes = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut bytes);
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}-{hex}-{seq}")
}

fn validate_new_repo_name(raw: &str) -> Result<String, GitForgeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(GitForgeError::InvalidInput(
            "repository name is required".to_string(),
        ));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return Err(GitForgeError::InvalidInput(
            "repository name must not contain '/', '\\', or '..'".to_string(),
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(GitForgeError::InvalidInput(
            "repository name must not contain whitespace".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::gitforge::transport::{GitForgeHttpRequest, GitForgeHttpResponse};
    use crate::settings_store::SettingsStore;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_store(label: &str) -> (std::path::PathBuf, GitForgeStore) {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-gitforge-mgr-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
        let store = GitForgeStore::new(dir.join("missing-hub.db"), settings);
        (dir, store)
    }

    #[derive(Default)]
    struct CaptureNotifier {
        changes: AtomicUsize,
        pushes: Mutex<Vec<GitForgePushAlert>>,
    }

    impl GitForgeNotifier for CaptureNotifier {
        fn on_state_changed(&self) {
            self.changes.fetch_add(1, Ordering::Relaxed);
        }

        fn on_push(&self, alert: GitForgePushAlert) {
            self.pushes.lock().unwrap().push(alert);
        }
    }

    type HandlerFn = Box<
        dyn Fn(&GitForgeHttpRequest) -> Result<GitForgeHttpResponse, GitForgeError> + Send + Sync,
    >;

    struct MockTransport {
        handler: HandlerFn,
    }

    impl MockTransport {
        fn new<F>(f: F) -> Arc<Self>
        where
            F: Fn(&GitForgeHttpRequest) -> Result<GitForgeHttpResponse, GitForgeError>
                + Send
                + Sync
                + 'static,
        {
            Arc::new(Self {
                handler: Box::new(f),
            })
        }
    }

    impl GitForgeHttpTransport for MockTransport {
        fn send(
            &self,
            request: GitForgeHttpRequest,
        ) -> Result<GitForgeHttpResponse, GitForgeError> {
            (self.handler)(&request)
        }
    }

    fn json_resp(status: u16, body: &str) -> GitForgeHttpResponse {
        GitForgeHttpResponse {
            status,
            headers: HashMap::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn new_pr_push_alert_carries_typed_target_fields_and_preserves_payload() {
        let repo = WatchedRepo {
            id: "repo-1".to_string(),
            provider: GitProvider::Github,
            full_name: "acme/app".to_string(),
            ..Default::default()
        };
        let pr = PullRequestSummary {
            number: 42,
            title: "Add notifications".to_string(),
            author: "alice".to_string(),
            ..Default::default()
        };

        let alert = build_new_pr_push_alert(&repo, &pr);

        assert_eq!(alert.repo_id, "repo-1");
        assert_eq!(alert.repo_full_name, "acme/app");
        assert_eq!(alert.pr_number, 42);
        assert_eq!(alert.pr_title, "Add notifications");
        assert_eq!(alert.author, "alice");
        assert_eq!(alert.title, "New PR #42 · acme/app");
        assert_eq!(alert.body, "alice: Add notifications");
        assert_eq!(alert.tag, "git-pr-repo-1-42");
        assert_eq!(alert.url, "/#/prs/repo-1/42");
        assert_eq!(alert.kind, "git_pr");
    }

    #[test]
    fn poll_seeds_without_push_spam_then_notifies_on_new_ready_pr() {
        let (dir, store) = temp_store("push-dedup");
        let notifier = Arc::new(CaptureNotifier::default());
        let phase = Arc::new(AtomicUsize::new(0));
        let phase_clone = Arc::clone(&phase);

        let transport = MockTransport::new(move |req| {
            if req.url.ends_with("/user") {
                return Ok(json_resp(200, r#"{"login":"octocat"}"#));
            }
            if req.url.contains("/actions/runs") {
                return Ok(json_resp(200, r#"{"workflow_runs":[]}"#));
            }
            if req.url.contains("/pulls?state=open") {
                let p = phase_clone.load(Ordering::SeqCst);
                if p == 0 {
                    // Initial seed: PR #1 open, PR #2 draft
                    return Ok(json_resp(
                        200,
                        r#"[
                            {"number":1,"title":"Existing PR","state":"open","draft":false,"html_url":"https://github.com/acme/app/pull/1","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T01:00:00Z","user":{"login":"a"},"head":{"ref":"f1","sha":"111"},"base":{"ref":"main","sha":"000"}},
                            {"number":2,"title":"WIP PR","state":"open","draft":true,"html_url":"https://github.com/acme/app/pull/2","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T01:00:00Z","user":{"login":"b"},"head":{"ref":"f2","sha":"222"},"base":{"ref":"main","sha":"000"}}
                        ]"#,
                    ));
                }
                // Next poll: PR #2 becomes ready, PR #3 is brand new ready!
                return Ok(json_resp(
                    200,
                    r#"[
                        {"number":1,"title":"Existing PR","state":"open","draft":false,"html_url":"https://github.com/acme/app/pull/1","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T01:00:00Z","user":{"login":"a"},"head":{"ref":"f1","sha":"111"},"base":{"ref":"main","sha":"000"}},
                        {"number":2,"title":"Ready PR","state":"open","draft":false,"html_url":"https://github.com/acme/app/pull/2","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","user":{"login":"b"},"head":{"ref":"f2","sha":"222"},"base":{"ref":"main","sha":"000"}},
                        {"number":3,"title":"Brand new PR","state":"open","draft":false,"html_url":"https://github.com/acme/app/pull/3","created_at":"2026-12-10T03:00:00Z","updated_at":"2026-12-10T03:00:00Z","user":{"login":"c"},"head":{"ref":"f3","sha":"333"},"base":{"ref":"main","sha":"000"}}
                    ]"#,
                ));
            }
            Ok(json_resp(404, "{}"))
        });

        let mgr = GitForgeManager::new(store, transport, notifier.clone(), None);
        let acc = mgr
            .add_account(GitProvider::Github, "GH", "", "ghp_tok")
            .unwrap();
        let repo = mgr.add_watched_repo(&acc.id, "acme/app", true).unwrap();

        // Initial seed must NOT send any push notifications.
        assert_eq!(repo.open_pr_count, 2);
        assert!(notifier.pushes.lock().unwrap().is_empty());

        phase.store(1, Ordering::SeqCst);
        mgr.poll_all(true);

        let pushes = notifier.pushes.lock().unwrap().clone();
        assert_eq!(
            pushes.len(),
            2,
            "expected pushes for PR #2 (undrafted) and PR #3 (new)"
        );
        assert!(pushes.iter().any(|p| p.url.ends_with("/2")));
        assert!(pushes.iter().any(|p| p.url.ends_with("/3")));
        assert_eq!(mgr.open_pr_count(), 3);

        // Subsequent poll must not duplicate pushes.
        mgr.poll_all(true);
        assert_eq!(notifier.pushes.lock().unwrap().len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn groups_open_cherry_pick_under_merged_context_parent_without_double_counting() {
        let (dir, store) = temp_store("lineage");
        let notifier = Arc::new(CaptureNotifier::default());

        let transport = MockTransport::new(|req| {
            if req.url.ends_with("/user") {
                return Ok(json_resp(200, r#"{"username":"dev"}"#));
            }
            if req.url.contains("merge_requests?state=opened") {
                return Ok(json_resp(
                    200,
                    r#"[{"iid":25,"title":"Cherry-pick: Fix auth","description":"Cherry-picked from !12 (deadbeef)","state":"opened","source_branch":"cherry-pick-deadbeef","target_branch":"staging","sha":"9999aaaa","web_url":"https://gitlab.com/team/app/-/merge_requests/25","created_at":"2026-12-10T03:00:00Z","updated_at":"2026-12-10T03:00:00Z","author":{"username":"dev"}}]"#,
                ));
            }
            if req.url.ends_with("/merge_requests/12") {
                return Ok(json_resp(
                    200,
                    r#"{"iid":12,"title":"Fix auth","description":"","state":"merged","source_branch":"fix/auth","target_branch":"develop","merge_commit_sha":"deadbeef1234","web_url":"https://gitlab.com/team/app/-/merge_requests/12","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","merged_at":"2026-12-10T02:00:00Z","author":{"username":"alice"}}"#,
                ));
            }
            if req.url.contains("/pipelines") {
                return Ok(json_resp(200, "[]"));
            }
            Ok(json_resp(404, "{}"))
        });

        let mgr = GitForgeManager::new(store, transport, notifier, None);
        let acc = mgr
            .add_account(GitProvider::Gitlab, "GL", "", "glpat_tok")
            .unwrap();
        let repo = mgr.add_watched_repo(&acc.id, "team/app", true).unwrap();

        // open_pr_count must be 1 (only open MR !25, NOT merged parent !12).
        assert_eq!(mgr.open_pr_count(), 1);

        let open_grouped = mgr.list_prs(Some(&repo.id), "open", false).unwrap();
        assert_eq!(open_grouped.len(), 1);
        assert_eq!(open_grouped[0].number, 12);
        assert!(open_grouped[0].is_context_parent);
        assert_eq!(open_grouped[0].cherry_picks.len(), 1);
        assert_eq!(open_grouped[0].cherry_picks[0].number, 25);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_open_prs_all_repos_returns_error_when_all_polls_fail_and_cache_empty() {
        let (dir, store) = temp_store("poll-all-fail");
        let notifier = Arc::new(CaptureNotifier::default());
        let fail_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fail_clone = Arc::clone(&fail_flag);

        let transport = MockTransport::new(move |req| {
            if req.url.ends_with("/user") {
                return Ok(json_resp(200, r#"{"login":"octocat"}"#));
            }
            if req.url.contains("/pulls?state=open") {
                if fail_clone.load(Ordering::SeqCst) {
                    return Ok(json_resp(
                        500,
                        r#"{"message":"upstream boom for ghp_secret_tok"}"#,
                    ));
                }
                return Ok(json_resp(200, "[]"));
            }
            if req.url.contains("/actions/runs") {
                return Ok(json_resp(200, r#"{"workflow_runs":[]}"#));
            }
            Ok(json_resp(404, "{}"))
        });

        let mgr = GitForgeManager::new(store, transport, notifier, None);
        let acc = mgr
            .add_account(GitProvider::Github, "GH", "", "ghp_secret_tok")
            .unwrap();
        let _r1 = mgr.add_watched_repo(&acc.id, "acme/one", true).unwrap();
        let _r2 = mgr.add_watched_repo(&acc.id, "acme/two", true).unwrap();

        fail_flag.store(true, Ordering::SeqCst);
        let err = mgr.list_prs(None, "open", true).unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("ghp_secret_tok"), "token leaked: {msg}");
        assert!(msg.contains("[REDACTED]"), "expected redaction: {msg}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_open_prs_all_repos_keeps_results_when_only_one_repo_fails() {
        let (dir, store) = temp_store("poll-partial-fail");
        let notifier = Arc::new(CaptureNotifier::default());
        let fail_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fail_clone = Arc::clone(&fail_flag);

        let transport = MockTransport::new(move |req| {
            if req.url.ends_with("/user") {
                return Ok(json_resp(200, r#"{"login":"octocat"}"#));
            }
            if req.url.contains("/acme/one/pulls?state=open") {
                return Ok(json_resp(
                    200,
                    r#"[{"number":1,"title":"Alive PR","state":"open","draft":false,"html_url":"https://github.com/acme/one/pull/1","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","user":{"login":"alice"},"head":{"ref":"a","sha":"111"},"base":{"ref":"main","sha":"000"}}]"#,
                ));
            }
            if req.url.contains("/acme/two/pulls?state=open") {
                if fail_clone.load(Ordering::SeqCst) {
                    return Ok(json_resp(500, r#"{"message":"boom"}"#));
                }
                return Ok(json_resp(200, "[]"));
            }
            if req.url.contains("/actions/runs") {
                return Ok(json_resp(200, r#"{"workflow_runs":[]}"#));
            }
            Ok(json_resp(404, "{}"))
        });

        let mgr = GitForgeManager::new(store, transport, notifier, None);
        let acc = mgr
            .add_account(GitProvider::Github, "GH", "", "ghp_tok")
            .unwrap();
        let _r1 = mgr.add_watched_repo(&acc.id, "acme/one", true).unwrap();
        let _r2 = mgr.add_watched_repo(&acc.id, "acme/two", true).unwrap();

        fail_flag.store(true, Ordering::SeqCst);
        let prs = mgr.list_prs(None, "open", true).unwrap();
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].title, "Alive PR");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_remote_repo_rejects_invalid_names() {
        let (dir, store) = temp_store("create-invalid");
        let notifier = Arc::new(CaptureNotifier::default());
        let transport = MockTransport::new(|req| {
            if req.url.ends_with("/user") {
                return Ok(json_resp(200, r#"{"login":"octocat"}"#));
            }
            panic!("unexpected upstream request: {} {}", req.method, req.url);
        });
        let mgr = GitForgeManager::new(store, transport, notifier, None);
        let acc = mgr
            .add_account(GitProvider::Github, "GH", "", "ghp_tok")
            .unwrap();

        for bad in ["", "   ", "my repo", "owner/repo", "bad..name"] {
            let err = mgr
                .create_remote_repo(
                    &acc.id,
                    &CreateRemoteRepoInput {
                        name: bad.to_string(),
                        ..Default::default()
                    },
                )
                .unwrap_err();
            assert!(
                matches!(err, GitForgeError::InvalidInput(_)),
                "expected InvalidInput for '{bad}', got {err:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_remote_repo_auto_watches_and_scrubs_errors() {
        let (dir, store) = temp_store("create-watch");
        let notifier = Arc::new(CaptureNotifier::default());
        let should_fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fail_clone = Arc::clone(&should_fail);

        let transport = MockTransport::new(move |req| {
            if req.url.ends_with("/user") {
                return Ok(json_resp(200, r#"{"login":"octocat"}"#));
            }
            if req.method == "POST" && req.url.ends_with("/user/repos") {
                if fail_clone.load(Ordering::SeqCst) {
                    return Ok(json_resp(
                        422,
                        r#"{"message":"Repository exists for ghp_secret_99"}"#,
                    ));
                }
                return Ok(json_resp(
                    201,
                    r#"{"full_name":"octocat/fresh","default_branch":"main","html_url":"https://github.com/octocat/fresh","clone_url":"https://github.com/octocat/fresh.git","private":true}"#,
                ));
            }
            if req.url.contains("/pulls?state=open") {
                return Ok(json_resp(200, "[]"));
            }
            Ok(json_resp(404, "{}"))
        });

        let mgr = GitForgeManager::new(store, transport, notifier, None);
        let acc = mgr
            .add_account(GitProvider::Github, "GH", "", "ghp_secret_99")
            .unwrap();

        let created = mgr
            .create_remote_repo(
                &acc.id,
                &CreateRemoteRepoInput {
                    name: "fresh".to_string(),
                    private: true,
                    watch: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(created.full_name, "octocat/fresh");
        assert!(created.watched_repo.is_some());
        assert_eq!(mgr.list_watched_repos().len(), 1);

        should_fail.store(true, Ordering::SeqCst);
        let err = mgr
            .create_remote_repo(
                &acc.id,
                &CreateRemoteRepoInput {
                    name: "fresh".to_string(),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(!err.to_string().contains("ghp_secret_99"));
        assert!(err.to_string().contains("[REDACTED]"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_create_pr_github_gitlab_and_validation() {
        let (dir, store) = temp_store("create-pr-gh-gl");
        let notifier = Arc::new(CaptureNotifier::default());
        let transport = MockTransport::new(|req| {
            if req.url.ends_with("/user") {
                if req.url.contains("gitlab") {
                    return Ok(json_resp(200, r#"{"username":"gluser"}"#));
                }
                return Ok(json_resp(200, r#"{"login":"octocat"}"#));
            }
            if req.url.ends_with("/repos/octocat/demo") {
                return Ok(json_resp(
                    200,
                    r#"{"full_name":"octocat/demo","default_branch":"main","html_url":"https://github.com/octocat/demo"}"#,
                ));
            }
            if req.url.ends_with("/projects/group%2Fdemo") {
                return Ok(json_resp(
                    200,
                    r#"{"path_with_namespace":"group/demo","default_branch":"main","web_url":"https://gitlab.example.com/group/demo"}"#,
                ));
            }
            if req.method == "POST" && req.url.ends_with("/repos/octocat/demo/pulls") {
                return Ok(json_resp(
                    201,
                    r#"{"number":42,"title":"Add Hybrid DAG","html_url":"https://github.com/octocat/demo/pull/42","draft":false,"head":{"ref":"feat/hybrid"},"base":{"ref":"main"}}"#,
                ));
            }
            if req.method == "POST" && req.url.ends_with("/projects/group%2Fdemo/merge_requests") {
                let body_str = String::from_utf8_lossy(req.body.as_deref().unwrap_or(&[]));
                assert!(body_str.contains("Draft: Add Hybrid DAG"));
                return Ok(json_resp(
                    201,
                    r#"{"iid":7,"title":"Draft: Add Hybrid DAG","web_url":"https://gitlab.example.com/group/demo/-/merge_requests/7","draft":true,"source_branch":"feat/hybrid","target_branch":"main"}"#,
                ));
            }
            Ok(json_resp(404, "{}"))
        });

        let mgr = GitForgeManager::new(store, transport, notifier, None);
        let gh_acc = mgr
            .add_account(GitProvider::Github, "GH", "", "ghp_tok")
            .unwrap();
        let gh_repo = mgr
            .add_watched_repo(&gh_acc.id, "octocat/demo", false)
            .unwrap();

        // Validation: empty title / same branch.
        assert!(
            mgr.create_pr(
                &gh_repo.id,
                &PRCreateInput {
                    title: " ".to_string(),
                    head_branch: "feat/hybrid".to_string(),
                    base_branch: "main".to_string(),
                    ..Default::default()
                },
            )
            .is_err()
        );
        assert!(
            mgr.create_pr(
                &gh_repo.id,
                &PRCreateInput {
                    title: "Same branch".to_string(),
                    head_branch: "main".to_string(),
                    base_branch: "main".to_string(),
                    ..Default::default()
                },
            )
            .is_err()
        );

        let gh_pr = mgr
            .create_pr(
                &gh_repo.id,
                &PRCreateInput {
                    title: "Add Hybrid DAG".to_string(),
                    body: "Summary".to_string(),
                    head_branch: "feat/hybrid".to_string(),
                    base_branch: "main".to_string(),
                    draft: false,
                },
            )
            .unwrap();
        assert_eq!(gh_pr.number, 42);
        assert_eq!(gh_pr.html_url, "https://github.com/octocat/demo/pull/42");

        let gl_acc = mgr
            .add_account(
                GitProvider::Gitlab,
                "GL",
                "https://gitlab.example.com",
                "glpat_tok",
            )
            .unwrap();
        let gl_repo = mgr
            .add_watched_repo(&gl_acc.id, "group/demo", false)
            .unwrap();
        let gl_mr = mgr
            .create_pr(
                &gl_repo.id,
                &PRCreateInput {
                    title: "Add Hybrid DAG".to_string(),
                    body: "Summary".to_string(),
                    head_branch: "feat/hybrid".to_string(),
                    base_branch: "main".to_string(),
                    draft: true,
                },
            )
            .unwrap();
        assert_eq!(gl_mr.number, 7);
        assert!(gl_mr.draft);
        assert_eq!(
            gl_mr.html_url,
            "https://gitlab.example.com/group/demo/-/merge_requests/7"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_repo_skips_state_changed_notification_when_open_prs_unchanged() {
        let (dir, store) = temp_store("poll-no-churn");
        let notifier = Arc::new(CaptureNotifier::default());

        let transport = MockTransport::new(|req| {
            if req.url.ends_with("/user") {
                return Ok(json_resp(200, r#"{"login":"octocat"}"#));
            }
            if req.url.contains("/pulls?state=open") {
                return Ok(json_resp(
                    200,
                    r#"[{"number":1,"title":"Stable PR","state":"open","draft":false,"html_url":"https://github.com/acme/one/pull/1","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","user":{"login":"alice"},"head":{"ref":"a","sha":"111"},"base":{"ref":"main","sha":"000"}}]"#,
                ));
            }
            if req.url.contains("/actions/runs") {
                return Ok(json_resp(200, r#"{"workflow_runs":[]}"#));
            }
            Ok(json_resp(404, "{}"))
        });

        let mgr = GitForgeManager::new(
            store,
            transport,
            Arc::clone(&notifier) as Arc<dyn GitForgeNotifier>,
            None,
        );
        let acc = mgr
            .add_account(GitProvider::Github, "GH", "", "ghp_tok")
            .unwrap();
        let repo = mgr.add_watched_repo(&acc.id, "acme/one", true).unwrap();

        let changes_after_add = notifier.changes.load(Ordering::Relaxed);
        assert!(mgr.poll_repo(&repo, true).unwrap());
        assert_eq!(
            notifier.changes.load(Ordering::Relaxed),
            changes_after_add,
            "unchanged poll must not emit on_state_changed"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
