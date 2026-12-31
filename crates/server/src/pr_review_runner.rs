use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use agent_desk_core::acp::manager::{
    SessionCreateFailedCallback, SessionCreatedCallback, StartSessionOptions,
};
use agent_desk_core::acp::{AcpEvent, AcpUpdateKind, AgentRuntime};
use agent_desk_core::agent_store::{agent_type_from_session_id, record_agent_session_created};
use agent_desk_core::coding_agents::is_integrated_coding_agent;
use agent_desk_core::gitforge::{
    GitForgeError, GitForgeManager, PRAgentReviewContextMode, PRAgentReviewRun,
    PRAgentReviewStatus, PRReviewDraft, PullRequestDetail, build_pr_agent_review_prompt,
    merge_agent_review_into_draft, parse_agent_review_output, redact_token,
};
use agent_desk_core::metadata::{MAX_SESSION_TITLE_CHARS, set_session_title};
use agent_desk_core::models::{AgentType, Session};
use agent_desk_core::review_prompt::ReviewFocusPreset;
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::workflow::{
    MAX_PLANNING_OUTPUT_CHARS, extract_latest_assistant_output_with_limit,
    is_tool_only_message_content, tail_chars,
};
use agent_desk_core::workspace::{WorkspacePaths, load_session_messages_with_store};
use agent_desk_core::worktree::{
    PR_REVIEW_WORKTREE_PREFIX, WORKTREE_DIR_NAME, prepare_pr_review_worktree,
    remove_pr_review_worktree, sweep_stale_pr_review_worktrees,
};
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};

use crate::hook_bridge::HookBridge;
use crate::live::{ServerLiveState, WsServerMessage};
use crate::routes::{
    ServerUiEvent, emit_metadata_resync_parts, emit_ui_event_to, extract_project_name_from_path,
    load_merged_snapshot_blocking, now_epoch_ms, read_unpoisoned,
    stop_session_coordinated_blocking,
};

const CREATE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(45);
const HANDSHAKE_POLL_INTERVAL: Duration = Duration::from_millis(25);
const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(50);
const INTERRUPTED_BY_RESTART_MSG: &str = "Interrupted by server restart";
const INTERRUPTED_BY_SHUTDOWN_MSG: &str = "Interrupted by server shutdown";

static RUN_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Request payload for launching an AI agent review on a pull/merge request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRAgentReviewRequest {
    #[serde(default, alias = "agent")]
    pub agent_type: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub focus_preset: ReviewFocusPreset,
    #[serde(default, alias = "customInstructions")]
    pub extra_instructions: Option<String>,
}

/// Shared handles required to construct a [`PrAgentReviewRunner`].
pub struct PrAgentReviewRunnerConfig {
    pub git_forge: Arc<GitForgeManager>,
    pub acp: Arc<AgentRuntime>,
    pub live: Arc<RwLock<ServerLiveState>>,
    pub paths: WorkspacePaths,
    pub settings_store: Option<Arc<SettingsStore>>,
    pub hook_bridge: Arc<HookBridge>,
    pub ws_tx: broadcast::Sender<WsServerMessage>,
    pub ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
    pub shutdown_rx: watch::Receiver<bool>,
}

/// Summary returned by [`PrAgentReviewRunner::run_startup_sweep`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrReviewStartupSweepReport {
    pub swept_worktrees: usize,
    pub marked_failed_drafts: usize,
}

#[derive(Debug)]
struct ActivePrReviewRun {
    run_id: String,
    session_id: Mutex<Option<String>>,
    worktree: Mutex<Option<(PathBuf, PathBuf)>>,
    cancelled: AtomicBool,
}

impl ActivePrReviewRun {
    fn new(run_id: String) -> Self {
        Self {
            run_id,
            session_id: Mutex::new(None),
            worktree: Mutex::new(None),
            cancelled: AtomicBool::new(false),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn mark_cancelled(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    fn set_session_id(&self, sid: String) {
        *lock_unpoisoned(&self.session_id) = Some(sid);
    }

    fn session_id(&self) -> Option<String> {
        lock_unpoisoned(&self.session_id).clone()
    }

    fn set_worktree(&self, repo_root: PathBuf, worktree_path: PathBuf) {
        *lock_unpoisoned(&self.worktree) = Some((repo_root, worktree_path));
    }

    fn worktree_repo_root(&self) -> Option<PathBuf> {
        lock_unpoisoned(&self.worktree)
            .as_ref()
            .map(|(root, _)| root.clone())
    }

    fn cleanup_worktree(&self) {
        let mut guard = lock_unpoisoned(&self.worktree);
        if let Some((repo_root, worktree_path)) = guard.take()
            && let Err(err) = remove_pr_review_worktree(&repo_root, &worktree_path)
        {
            eprintln!(
                "[agent-desk-server] warning: failed to remove PR review worktree {}: {err}",
                worktree_path.display()
            );
        }
    }
}

#[derive(Debug, Default)]
struct StreamCollector {
    assistant_text: String,
    pending_break: bool,
}

impl StreamCollector {
    fn push_update(&mut self, kind: AcpUpdateKind, text: &str) {
        match kind {
            AcpUpdateKind::AgentMessageChunk => {
                if self.pending_break
                    && !self.assistant_text.is_empty()
                    && !self.assistant_text.ends_with('\n')
                    && !text.starts_with('\n')
                {
                    self.assistant_text.push_str("\n\n");
                }
                self.pending_break = false;
                self.assistant_text.push_str(text);
            }
            AcpUpdateKind::ToolActivity => {
                if !self.assistant_text.trim().is_empty() {
                    self.pending_break = true;
                }
            }
            AcpUpdateKind::AgentThoughtChunk | AcpUpdateKind::OtherSummary => {}
        }
    }
}

enum WatchOutcome {
    Completed {
        cancelled: bool,
        error: Option<String>,
    },
    Failed(String),
    CancelledByCaller,
    Shutdown,
}

struct DraftWriteContext {
    git_forge: Arc<GitForgeManager>,
    draft_mu: Arc<Mutex<()>>,
    ws_tx: broadcast::Sender<WsServerMessage>,
    ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
}

/// Orchestrates read-only PR/MR code reviews by coding agents with isolated detached worktrees
/// (or `diff_only` fallback), draft merging, cancellation, and startup sweep recovery.
pub struct PrAgentReviewRunner {
    git_forge: Arc<GitForgeManager>,
    acp: Arc<AgentRuntime>,
    live: Arc<RwLock<ServerLiveState>>,
    paths: WorkspacePaths,
    settings_store: Option<Arc<SettingsStore>>,
    hook_bridge: Arc<HookBridge>,
    ws_tx: broadcast::Sender<WsServerMessage>,
    ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
    shutdown_rx: watch::Receiver<bool>,
    active_runs: Arc<Mutex<HashMap<String, Arc<ActivePrReviewRun>>>>,
    draft_mu: Arc<Mutex<()>>,
}

impl PrAgentReviewRunner {
    /// Creates a new runner sharing the embedded server's GitForge, ACP, live, and event handles.
    pub fn new(cfg: PrAgentReviewRunnerConfig) -> Self {
        Self {
            git_forge: cfg.git_forge,
            acp: cfg.acp,
            live: cfg.live,
            paths: cfg.paths,
            settings_store: cfg.settings_store,
            hook_bridge: cfg.hook_bridge,
            ws_tx: cfg.ws_tx,
            ui_event_tx: cfg.ui_event_tx,
            shutdown_rx: cfg.shutdown_rx,
            active_runs: Arc::new(Mutex::new(HashMap::new())),
            draft_mu: Arc::new(Mutex::new(())),
        }
    }

    /// Returns `true` when an in-memory agent review run is active for `(repo_id, number)`.
    pub fn has_active_run(&self, repo_id: &str, number: i64) -> bool {
        let key = make_pr_key(repo_id, number);
        lock_unpoisoned(&self.active_runs).contains_key(&key)
    }

    /// Launches a read-only agent review for PR/MR `(repo_id, number)`.
    pub fn start_agent_review(
        &self,
        repo_id: &str,
        number: i64,
        req: PRAgentReviewRequest,
    ) -> Result<PRReviewDraft, GitForgeError> {
        let clean_repo_id = repo_id.trim();
        if clean_repo_id.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "repo id is required".to_string(),
            ));
        }
        if number <= 0 {
            return Err(GitForgeError::InvalidInput(
                "pull request number must be positive".to_string(),
            ));
        }
        if *self.shutdown_rx.borrow() {
            return Err(GitForgeError::Conflict(
                "Server is shutting down".to_string(),
            ));
        }

        let (agent_type, resolved_model) = self.resolve_and_validate_agent(&req)?;

        let pr_key = make_pr_key(clean_repo_id, number);
        let run_id = generate_run_id();
        let run_handle = Arc::new(ActivePrReviewRun::new(run_id.clone()));
        {
            let mut active = lock_unpoisoned(&self.active_runs);
            if active.contains_key(&pr_key) {
                return Err(GitForgeError::Conflict(format!(
                    "An agent review is already running for PR #{number}"
                )));
            }
            active.insert(pr_key.clone(), Arc::clone(&run_handle));
        }

        let bundle = match self.git_forge.get_pr_detail_bundle(clean_repo_id, number) {
            Ok(bundle) => bundle,
            Err(err) => {
                remove_active_run(&self.active_runs, &pr_key, &run_id);
                return Err(err);
            }
        };
        let account_pat = lookup_account_pat(&self.git_forge, clean_repo_id);
        let head_sha = effective_pr_head_sha(&bundle.detail).to_string();

        let (context_mode, workspace_path) = self.resolve_review_context(
            clean_repo_id,
            number,
            &run_id,
            &run_handle,
            &bundle.detail,
            account_pat.as_deref(),
        );

        if run_handle.is_cancelled() {
            run_handle.cleanup_worktree();
            remove_active_run(&self.active_runs, &pr_key, &run_id);
            return Err(GitForgeError::Conflict(
                "Agent review was cancelled".to_string(),
            ));
        }

        let prompt = build_pr_agent_review_prompt(
            &bundle.detail,
            &bundle.file_patches,
            req.focus_preset,
            req.extra_instructions.as_deref(),
            context_mode,
        );
        let initial_draft = {
            let _guard = lock_unpoisoned(&self.draft_mu);
            if run_handle.is_cancelled() {
                drop(_guard);
                run_handle.cleanup_worktree();
                remove_active_run(&self.active_runs, &pr_key, &run_id);
                return Err(GitForgeError::Conflict(
                    "Agent review was cancelled".to_string(),
                ));
            }
            let mut draft = match self.git_forge.get_review_draft(clean_repo_id, number) {
                Ok(Some(existing)) => existing,
                Ok(None) => PRReviewDraft::default(),
                Err(err) => {
                    drop(_guard);
                    run_handle.cleanup_worktree();
                    remove_active_run(&self.active_runs, &pr_key, &run_id);
                    return Err(err);
                }
            };
            if draft.head_sha.trim().is_empty() && !head_sha.is_empty() {
                draft.head_sha = head_sha.clone();
            }
            draft.agent_run = Some(PRAgentReviewRun {
                run_id: run_id.clone(),
                status: PRAgentReviewStatus::Running,
                agent_type: agent_type.clone(),
                model: resolved_model.clone().unwrap_or_default(),
                focus_preset: focus_preset_key(req.focus_preset).to_string(),
                context_mode,
                session_id: String::new(),
                started_at: now_epoch_ms(),
                finished_at: None,
                error: String::new(),
            });
            match self
                .git_forge
                .save_review_draft(clean_repo_id, number, draft)
            {
                Ok(saved) => saved,
                Err(err) => {
                    drop(_guard);
                    run_handle.cleanup_worktree();
                    remove_active_run(&self.active_runs, &pr_key, &run_id);
                    return Err(err);
                }
            }
        };
        broadcast_gitforge_updated(&self.ws_tx, &self.ui_event_tx);

        // Subscribe before launching so fast turns never lose updates or completion events.
        let acp_rx = self.acp.subscribe();
        let (created_tx, created_rx) = mpsc::sync_channel::<Result<String, String>>(1);
        let session_title = format_review_session_title(
            number,
            &bundle.detail.summary.repo_full_name,
            clean_repo_id,
        );
        let project_name = extract_project_name_from_path(&workspace_path)
            .unwrap_or_else(|| "workspace".to_string());

        let draft_ctx = DraftWriteContext {
            git_forge: Arc::clone(&self.git_forge),
            draft_mu: Arc::clone(&self.draft_mu),
            ws_tx: self.ws_tx.clone(),
            ui_event_tx: Arc::clone(&self.ui_event_tx),
        };

        let on_created: SessionCreatedCallback = {
            let run_handle = Arc::clone(&run_handle);
            let active_runs = Arc::clone(&self.active_runs);
            let pr_key = pr_key.clone();
            let run_id = run_id.clone();
            let repo_id = clean_repo_id.to_string();
            let acp = Arc::clone(&self.acp);
            let hook_bridge = Arc::clone(&self.hook_bridge);
            let live = Arc::clone(&self.live);
            let paths = self.paths.clone();
            let store_opt = self.settings_store.clone();
            let ws_tx = self.ws_tx.clone();
            let ui_event_tx = Arc::clone(&self.ui_event_tx);
            let draft_git_forge = Arc::clone(&draft_ctx.git_forge);
            let draft_mu = Arc::clone(&draft_ctx.draft_mu);
            let agent_for_cb = agent_type.clone();
            let ws_for_cb = workspace_path.clone();
            let prompt_for_cb = prompt.clone();
            let tx = created_tx.clone();

            Box::new(move |new_sid: &str| {
                let sid = new_sid.trim().to_string();
                run_handle.set_session_id(sid.clone());
                if run_handle.is_cancelled() {
                    let _ = stop_session_coordinated_blocking(
                        &acp,
                        &hook_bridge,
                        &live,
                        &ws_tx,
                        &ui_event_tx,
                        &paths,
                        store_opt.as_deref(),
                        &sid,
                    );
                    run_handle.cleanup_worktree();
                    remove_active_run(&active_runs, &pr_key, &run_id);
                    let _ = tx.send(Err("cancelled".to_string()));
                    return;
                }

                if let Some(ref store) = store_opt {
                    let now_ms = now_epoch_ms();
                    if matches!(
                        agent_for_cb,
                        AgentType::Cline
                            | AgentType::Cursor
                            | AgentType::Devin
                            | AgentType::OpenCode
                            | AgentType::Codex
                    ) && let Err(err) = record_agent_session_created(
                        store,
                        &agent_for_cb,
                        &sid,
                        &ws_for_cb,
                        &project_name,
                        &prompt_for_cb,
                        now_ms,
                    ) {
                        eprintln!(
                            "[agent-desk-server] warning: failed to save PR review {} session {sid}: {err}",
                            agent_for_cb.display_name()
                        );
                    }
                    if let Err(err) = set_session_title(store, &sid, &session_title) {
                        eprintln!(
                            "[agent-desk-server] warning: failed to set PR review session title for {sid}: {err}"
                        );
                    }
                    emit_metadata_resync_parts(&ws_tx, &ui_event_tx);
                }

                let updated = {
                    let _guard = lock_unpoisoned(&draft_mu);
                    if !run_handle.is_cancelled()
                        && let Ok(Some(mut draft)) =
                            draft_git_forge.get_review_draft(&repo_id, number)
                        && let Some(ref mut run) = draft.agent_run
                        && run.run_id == run_id
                        && run.status == PRAgentReviewStatus::Running
                    {
                        run.session_id = sid.clone();
                        draft_git_forge
                            .save_review_draft(&repo_id, number, draft)
                            .is_ok()
                    } else {
                        false
                    }
                };
                if updated {
                    broadcast_gitforge_updated(&ws_tx, &ui_event_tx);
                }

                let _ = tx.send(Ok(sid));
            })
        };

        let on_create_failed: SessionCreateFailedCallback = {
            let run_handle = Arc::clone(&run_handle);
            let active_runs = Arc::clone(&self.active_runs);
            let pr_key = pr_key.clone();
            let run_id = run_id.clone();
            let repo_id = clean_repo_id.to_string();
            let pat = account_pat.clone();
            let draft_git_forge = Arc::clone(&draft_ctx.git_forge);
            let draft_mu = Arc::clone(&draft_ctx.draft_mu);
            let ws_tx = draft_ctx.ws_tx.clone();
            let ui_event_tx = Arc::clone(&draft_ctx.ui_event_tx);
            let tx = created_tx;

            Box::new(move |err: String| {
                run_handle.cleanup_worktree();
                remove_active_run(&active_runs, &pr_key, &run_id);
                let clean_err = redact_optional(&err, pat.as_deref());
                mark_run_failed_if_active(
                    &draft_git_forge,
                    &draft_mu,
                    &ws_tx,
                    &ui_event_tx,
                    &run_handle,
                    &repo_id,
                    number,
                    &run_id,
                    &clean_err,
                );
                let _ = tx.send(Err(clean_err));
            })
        };

        if let Err(err) = self.acp.start_session_for_agent(
            agent_type.clone(),
            workspace_path,
            prompt,
            StartSessionOptions {
                model: resolved_model,
                dispatched_prompt: None,
                attachments: Vec::new(),
                on_created: Some(on_created),
                on_create_failed: Some(on_create_failed),
                suppress_create_failed_event: false,
            },
        ) {
            run_handle.cleanup_worktree();
            remove_active_run(&self.active_runs, &pr_key, &run_id);
            let clean_err = redact_optional(&err.to_string(), account_pat.as_deref());
            mark_run_failed_if_active(
                &self.git_forge,
                &self.draft_mu,
                &self.ws_tx,
                &self.ui_event_tx,
                &run_handle,
                clean_repo_id,
                number,
                &run_id,
                &clean_err,
            );
            return Err(GitForgeError::Upstream(clean_err));
        }

        let watch_repo_id = clean_repo_id.to_string();
        let watch_pr_key = pr_key.clone();
        let watch_run_id = run_id.clone();
        let watch_run_handle = Arc::clone(&run_handle);
        let watch_active_runs = Arc::clone(&self.active_runs);
        let watch_acp = Arc::clone(&self.acp);
        let watch_live = Arc::clone(&self.live);
        let watch_paths = self.paths.clone();
        let watch_store = self.settings_store.clone();
        let watch_hook_bridge = Arc::clone(&self.hook_bridge);
        let watch_shutdown_rx = self.shutdown_rx.clone();
        let watch_file_patches = bundle.file_patches;
        let watch_head_sha = head_sha;
        let watch_agent_type = agent_type;
        let watch_pat = account_pat;

        if let Err(err) = thread::Builder::new()
            .name("agent-desk-pr-review-watch".to_string())
            .spawn(move || {
                watch_review_session(
                    watch_repo_id,
                    number,
                    watch_pr_key,
                    watch_run_id,
                    watch_run_handle,
                    watch_active_runs,
                    draft_ctx,
                    watch_acp,
                    watch_live,
                    watch_paths,
                    watch_store,
                    watch_hook_bridge,
                    watch_shutdown_rx,
                    acp_rx,
                    created_rx,
                    watch_agent_type,
                    watch_head_sha,
                    watch_file_patches,
                    watch_pat,
                );
            })
        {
            if let Some(sid) = run_handle.session_id() {
                let _ = self.acp.cancel_session(&sid);
            }
            run_handle.cleanup_worktree();
            remove_active_run(&self.active_runs, &pr_key, &run_id);
            let clean_err = format!("Failed to spawn PR review watcher thread: {err}");
            mark_run_failed_if_active(
                &self.git_forge,
                &self.draft_mu,
                &self.ws_tx,
                &self.ui_event_tx,
                &run_handle,
                clean_repo_id,
                number,
                &run_id,
                &clean_err,
            );
            return Err(GitForgeError::Storage(clean_err));
        }

        Ok(initial_draft)
    }

    /// Cancels an active agent review for PR/MR `(repo_id, number)`, cleaning up its worktree.
    pub fn cancel_agent_review(
        &self,
        repo_id: &str,
        number: i64,
    ) -> Result<PRReviewDraft, GitForgeError> {
        let clean_repo_id = repo_id.trim();
        if clean_repo_id.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "repo id is required".to_string(),
            ));
        }
        if number <= 0 {
            return Err(GitForgeError::InvalidInput(
                "pull request number must be positive".to_string(),
            ));
        }

        let pr_key = make_pr_key(clean_repo_id, number);
        let active_opt = lock_unpoisoned(&self.active_runs).remove(&pr_key);

        if let Some(handle) = active_opt {
            handle.mark_cancelled();
            if let Some(sid) = handle.session_id()
                && !sid.trim().is_empty()
            {
                let _ = stop_session_coordinated_blocking(
                    &self.acp,
                    &self.hook_bridge,
                    &self.live,
                    &self.ws_tx,
                    &self.ui_event_tx,
                    &self.paths,
                    self.settings_store.as_deref(),
                    &sid,
                );
            }
            handle.cleanup_worktree();

            let saved = {
                let _guard = lock_unpoisoned(&self.draft_mu);
                let mut draft = self
                    .git_forge
                    .get_review_draft(clean_repo_id, number)?
                    .unwrap_or_default();
                let run = draft.agent_run.get_or_insert_with(|| PRAgentReviewRun {
                    run_id: handle.run_id.clone(),
                    ..Default::default()
                });
                run.status = PRAgentReviewStatus::Cancelled;
                run.finished_at = Some(now_epoch_ms());
                run.error.clear();
                self.git_forge
                    .save_review_draft(clean_repo_id, number, draft)?
            };
            broadcast_gitforge_updated(&self.ws_tx, &self.ui_event_tx);
            return Ok(saved);
        }

        let saved = {
            let _guard = lock_unpoisoned(&self.draft_mu);
            let Some(mut draft) = self.git_forge.get_review_draft(clean_repo_id, number)? else {
                return Err(GitForgeError::NotFound(format!(
                    "No active agent review for PR #{number}"
                )));
            };
            let Some(ref mut run) = draft.agent_run else {
                return Err(GitForgeError::NotFound(format!(
                    "No active agent review for PR #{number}"
                )));
            };
            if run.status != PRAgentReviewStatus::Running {
                return Err(GitForgeError::NotFound(format!(
                    "No active agent review for PR #{number}"
                )));
            }
            let sid = run.session_id.trim().to_string();
            if !sid.is_empty() {
                let _ = stop_session_coordinated_blocking(
                    &self.acp,
                    &self.hook_bridge,
                    &self.live,
                    &self.ws_tx,
                    &self.ui_event_tx,
                    &self.paths,
                    self.settings_store.as_deref(),
                    &sid,
                );
            }
            run.status = PRAgentReviewStatus::Cancelled;
            run.finished_at = Some(now_epoch_ms());
            run.error.clear();
            self.git_forge
                .save_review_draft(clean_repo_id, number, draft)?
        };
        broadcast_gitforge_updated(&self.ws_tx, &self.ui_event_tx);
        Ok(saved)
    }

    /// Sweeps stale `.worktrees/ad-pr-review-*` entries and marks orphaned `Running` drafts
    /// as `Failed("Interrupted by server restart")`.
    pub fn run_startup_sweep(&self) -> PrReviewStartupSweepReport {
        let mut report = PrReviewStartupSweepReport::default();

        let active_handles: Vec<Arc<ActivePrReviewRun>> = lock_unpoisoned(&self.active_runs)
            .values()
            .cloned()
            .collect();
        let active_repo_roots: HashSet<PathBuf> = active_handles
            .into_iter()
            .filter_map(|run| run.worktree_repo_root())
            .map(|root| canonicalize_best_effort(&root))
            .collect();

        let mut candidate_roots = Vec::new();
        let mut seen_roots = HashSet::new();
        let mut push_root = |path: PathBuf| {
            if !path.is_dir() {
                return;
            }
            let canon = canonicalize_best_effort(&path);
            if seen_roots.insert(canon) {
                candidate_roots.push(path);
            }
        };

        if let Ok((meta, _)) = load_merged_snapshot_blocking(
            &self.paths,
            self.settings_store.as_deref(),
            &self.live,
            now_epoch_ms(),
        ) {
            for project in meta.snapshot.projects {
                let trimmed = project.path.trim();
                if !trimmed.is_empty() {
                    push_root(PathBuf::from(trimmed));
                }
            }
        }

        for watched in self.git_forge.list_watched_repos() {
            if *self.shutdown_rx.borrow() {
                return report;
            }
            if let Ok(Some(repo_path)) = self.git_forge.find_local_repo_path(&watched.id) {
                push_root(repo_path);
            }
        }

        for repo_root in candidate_roots {
            if *self.shutdown_rx.borrow() {
                return report;
            }
            if active_repo_roots.contains(&canonicalize_best_effort(&repo_root)) {
                continue;
            }
            match sweep_stale_pr_review_worktrees(&repo_root) {
                Ok(removed) => {
                    report.swept_worktrees = report.swept_worktrees.saturating_add(removed);
                }
                Err(err) => {
                    eprintln!(
                        "[agent-desk-server] warning: failed to sweep stale PR review worktrees in {}: {err}",
                        repo_root.display()
                    );
                }
            }
        }

        let drafts = match self.git_forge.list_all_review_drafts() {
            Ok(drafts) => drafts,
            Err(err) => {
                eprintln!(
                    "[agent-desk-server] warning: failed to list PR review drafts during startup sweep: {err}"
                );
                return report;
            }
        };

        for (repo_id, number, _) in drafts {
            if *self.shutdown_rx.borrow() {
                break;
            }
            if self.has_active_run(&repo_id, number) {
                continue;
            }
            let _guard = lock_unpoisoned(&self.draft_mu);
            if self.has_active_run(&repo_id, number) {
                continue;
            }
            let Ok(Some(mut draft)) = self.git_forge.get_review_draft(&repo_id, number) else {
                continue;
            };
            let Some(ref mut run) = draft.agent_run else {
                continue;
            };
            if run.status != PRAgentReviewStatus::Running {
                continue;
            }
            let sid = run.session_id.trim();
            let session_active = !sid.is_empty() && {
                let live_active = {
                    let live = read_unpoisoned(&self.live);
                    live.streaming_turns.contains_key(sid)
                        || live
                            .pending_permissions
                            .values()
                            .any(|perm| perm.belongs_to_session(sid))
                };
                live_active || self.hook_bridge.has_pending_for_session(sid)
            };
            if session_active {
                continue;
            }
            run.status = PRAgentReviewStatus::Failed;
            run.finished_at = Some(now_epoch_ms());
            run.error = INTERRUPTED_BY_RESTART_MSG.to_string();
            match self.git_forge.save_review_draft(&repo_id, number, draft) {
                Ok(_) => {
                    report.marked_failed_drafts = report.marked_failed_drafts.saturating_add(1);
                }
                Err(err) => {
                    eprintln!(
                        "[agent-desk-server] warning: failed to mark interrupted PR review draft {repo_id}#{number}: {err}"
                    );
                }
            }
        }

        if report.marked_failed_drafts > 0 {
            broadcast_gitforge_updated(&self.ws_tx, &self.ui_event_tx);
        }

        report
    }

    fn resolve_and_validate_agent(
        &self,
        req: &PRAgentReviewRequest,
    ) -> Result<(AgentType, Option<String>), GitForgeError> {
        let settings = read_unpoisoned(&self.live).coding_agent_settings.clone();
        let agent_type = match req
            .agent_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                let parsed = AgentType::from_non_empty_str(raw).ok_or_else(|| {
                    GitForgeError::InvalidInput(format!("Unsupported coding agent '{raw}'"))
                })?;
                if !is_integrated_coding_agent(&parsed) {
                    return Err(GitForgeError::InvalidInput(format!(
                        "Unsupported coding agent '{raw}'"
                    )));
                }
                parsed
            }
            None => settings.effective_default_agent(),
        };

        if !settings.is_enabled(&agent_type) {
            return Err(GitForgeError::InvalidInput(format!(
                "Coding agent is disabled in Settings ({})",
                agent_type.display_name()
            )));
        }
        if !self.acp.has_agent(&agent_type) {
            return Err(GitForgeError::InvalidInput(format!(
                "Coding agent is unavailable ({})",
                agent_type.display_name()
            )));
        }

        let model = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                settings
                    .default_model_for(&agent_type)
                    .map(ToString::to_string)
            });
        Ok((agent_type, model))
    }

    fn resolve_review_context(
        &self,
        repo_id: &str,
        number: i64,
        run_id: &str,
        run_handle: &ActivePrReviewRun,
        detail: &PullRequestDetail,
        account_pat: Option<&str>,
    ) -> (PRAgentReviewContextMode, String) {
        match self.git_forge.find_local_repo_path(repo_id) {
            Ok(Some(repo_root)) => {
                match prepare_pr_review_worktree(
                    &repo_root,
                    run_id,
                    detail.summary.provider,
                    number,
                    account_pat,
                ) {
                    Ok(worktree_path) => {
                        run_handle.set_worktree(repo_root, worktree_path.clone());
                        let workspace = fs::canonicalize(&worktree_path)
                            .unwrap_or(worktree_path)
                            .to_string_lossy()
                            .into_owned();
                        (PRAgentReviewContextMode::Worktree, workspace)
                    }
                    Err(err) => {
                        eprintln!(
                            "[agent-desk-server] warning: PR review worktree prep failed for {repo_id}#{number}, falling back to diff_only: {}",
                            redact_optional(&err.to_string(), account_pat)
                        );
                        let partial = repo_root
                            .join(WORKTREE_DIR_NAME)
                            .join(format!("{PR_REVIEW_WORKTREE_PREFIX}{run_id}"));
                        if partial.exists() || fs::symlink_metadata(&partial).is_ok() {
                            let _ = remove_pr_review_worktree(&repo_root, &partial);
                        }
                        (
                            PRAgentReviewContextMode::DiffOnly,
                            resolve_diff_only_workspace(&self.paths),
                        )
                    }
                }
            }
            Ok(None) => (
                PRAgentReviewContextMode::DiffOnly,
                resolve_diff_only_workspace(&self.paths),
            ),
            Err(err) => {
                eprintln!(
                    "[agent-desk-server] warning: failed to look up local repo path for {repo_id}, falling back to diff_only: {}",
                    redact_optional(&err.to_string(), account_pat)
                );
                (
                    PRAgentReviewContextMode::DiffOnly,
                    resolve_diff_only_workspace(&self.paths),
                )
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn watch_review_session(
    repo_id: String,
    number: i64,
    pr_key: String,
    run_id: String,
    run_handle: Arc<ActivePrReviewRun>,
    active_runs: Arc<Mutex<HashMap<String, Arc<ActivePrReviewRun>>>>,
    draft_ctx: DraftWriteContext,
    acp: Arc<AgentRuntime>,
    live: Arc<RwLock<ServerLiveState>>,
    paths: WorkspacePaths,
    settings_store: Option<Arc<SettingsStore>>,
    hook_bridge: Arc<HookBridge>,
    shutdown_rx: watch::Receiver<bool>,
    acp_rx: mpsc::Receiver<AcpEvent>,
    created_rx: mpsc::Receiver<Result<String, String>>,
    agent_type: AgentType,
    head_sha: String,
    file_patches: HashMap<String, agent_desk_core::gitdiff::SessionFileDiff>,
    account_pat: Option<String>,
) {
    let mut buffered_chunks: HashMap<String, StreamCollector> = HashMap::new();
    let mut buffered_completions: HashMap<String, (bool, Option<String>)> = HashMap::new();

    // Phase 1: wait for session_id while buffering early ACP events for fast turns.
    let deadline = Instant::now() + CREATE_HANDSHAKE_TIMEOUT;
    let session_id = loop {
        if run_handle.is_cancelled() {
            run_handle.cleanup_worktree();
            remove_active_run(&active_runs, &pr_key, &run_id);
            return;
        }
        if *shutdown_rx.borrow() {
            run_handle.cleanup_worktree();
            remove_active_run(&active_runs, &pr_key, &run_id);
            mark_run_failed_if_active(
                &draft_ctx.git_forge,
                &draft_ctx.draft_mu,
                &draft_ctx.ws_tx,
                &draft_ctx.ui_event_tx,
                &run_handle,
                &repo_id,
                number,
                &run_id,
                INTERRUPTED_BY_SHUTDOWN_MSG,
            );
            return;
        }

        while let Ok(ev) = acp_rx.try_recv() {
            match ev {
                AcpEvent::Update {
                    session_id,
                    kind,
                    text,
                    ..
                } => {
                    buffered_chunks
                        .entry(session_id)
                        .or_default()
                        .push_update(kind, &text);
                }
                AcpEvent::TurnCompleted {
                    session_id,
                    cancelled,
                    error,
                } => {
                    buffered_completions.insert(session_id, (cancelled, error));
                }
                _ => {}
            }
        }

        match created_rx.recv_timeout(HANDSHAKE_POLL_INTERVAL) {
            Ok(Ok(sid)) => break sid,
            Ok(Err(_)) => {
                // `on_create_failed` (or cancelled `on_created`) already cleaned up & finalized.
                run_handle.cleanup_worktree();
                remove_active_run(&active_runs, &pr_key, &run_id);
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    run_handle.cleanup_worktree();
                    remove_active_run(&active_runs, &pr_key, &run_id);
                    mark_run_failed_if_active(
                        &draft_ctx.git_forge,
                        &draft_ctx.draft_mu,
                        &draft_ctx.ws_tx,
                        &draft_ctx.ui_event_tx,
                        &run_handle,
                        &repo_id,
                        number,
                        &run_id,
                        "Timed out waiting for agent session creation",
                    );
                    return;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(sid) = run_handle.session_id() {
                    break sid;
                }
                run_handle.cleanup_worktree();
                remove_active_run(&active_runs, &pr_key, &run_id);
                mark_run_failed_if_active(
                    &draft_ctx.git_forge,
                    &draft_ctx.draft_mu,
                    &draft_ctx.ws_tx,
                    &draft_ctx.ui_event_tx,
                    &run_handle,
                    &repo_id,
                    number,
                    &run_id,
                    "Agent session creation channel disconnected",
                );
                return;
            }
        }
    };

    // Phase 2: wait for turn completion of `session_id`.
    let mut collector = buffered_chunks.remove(&session_id).unwrap_or_default();
    let mut seen_streaming = false;
    let outcome = if let Some((cancelled, error)) = buffered_completions.remove(&session_id) {
        WatchOutcome::Completed { cancelled, error }
    } else {
        loop {
            if run_handle.is_cancelled() {
                break WatchOutcome::CancelledByCaller;
            }
            if *shutdown_rx.borrow() {
                break WatchOutcome::Shutdown;
            }
            match acp_rx.recv_timeout(WATCH_POLL_INTERVAL) {
                Ok(AcpEvent::Update {
                    session_id: ev_sid,
                    kind,
                    text,
                    ..
                }) if ev_sid == session_id => {
                    seen_streaming = true;
                    collector.push_update(kind, &text);
                }
                Ok(AcpEvent::TurnStarted {
                    session_id: ev_sid, ..
                }) if ev_sid == session_id => {
                    seen_streaming = true;
                }
                Ok(AcpEvent::TurnCompleted {
                    session_id: ev_sid,
                    cancelled,
                    error,
                }) if ev_sid == session_id => {
                    break WatchOutcome::Completed { cancelled, error };
                }
                Ok(AcpEvent::ProcessExited { reason }) => {
                    break WatchOutcome::Failed(reason);
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let live_outcome = {
                        let live_guard = read_unpoisoned(&live);
                        let is_streaming = live_guard.streaming_turns.contains_key(&session_id);
                        if is_streaming {
                            seen_streaming = true;
                            None
                        } else if live_guard
                            .last_completed_outputs_raw
                            .contains_key(&session_id)
                        {
                            Some(WatchOutcome::Completed {
                                cancelled: false,
                                error: None,
                            })
                        } else if let Some(err) = live_guard.session_errors.get(&session_id) {
                            Some(WatchOutcome::Completed {
                                cancelled: false,
                                error: Some(err.clone()),
                            })
                        } else if seen_streaming
                            && !live_guard
                                .pending_permissions
                                .values()
                                .any(|p| p.belongs_to_session(&session_id))
                            && !hook_bridge.has_pending_for_session(&session_id)
                        {
                            Some(WatchOutcome::Completed {
                                cancelled: false,
                                error: None,
                            })
                        } else {
                            None
                        }
                    };
                    if let Some(resolved) = live_outcome {
                        break resolved;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if run_handle.is_cancelled() {
                        break WatchOutcome::CancelledByCaller;
                    }
                    break WatchOutcome::Failed("Agent runtime disconnected".to_string());
                }
            }
        }
    };

    if matches!(outcome, WatchOutcome::Shutdown) {
        let _ = acp.cancel_session(&session_id);
    }

    // Phase 3: always clean up worktree & active-run entry before finalizing draft state.
    run_handle.cleanup_worktree();
    remove_active_run(&active_runs, &pr_key, &run_id);

    if run_handle.is_cancelled() || matches!(outcome, WatchOutcome::CancelledByCaller) {
        return;
    }

    match outcome {
        WatchOutcome::Shutdown => {
            mark_run_failed_if_active(
                &draft_ctx.git_forge,
                &draft_ctx.draft_mu,
                &draft_ctx.ws_tx,
                &draft_ctx.ui_event_tx,
                &run_handle,
                &repo_id,
                number,
                &run_id,
                INTERRUPTED_BY_SHUTDOWN_MSG,
            );
        }
        WatchOutcome::Completed {
            cancelled: true, ..
        } => {
            let updated = {
                let _guard = lock_unpoisoned(&draft_ctx.draft_mu);
                if !run_handle.is_cancelled()
                    && let Ok(Some(mut draft)) =
                        draft_ctx.git_forge.get_review_draft(&repo_id, number)
                    && let Some(ref mut run) = draft.agent_run
                    && run.run_id == run_id
                    && run.status == PRAgentReviewStatus::Running
                {
                    run.session_id = session_id;
                    run.status = PRAgentReviewStatus::Cancelled;
                    run.finished_at = Some(now_epoch_ms());
                    run.error.clear();
                    draft_ctx
                        .git_forge
                        .save_review_draft(&repo_id, number, draft)
                        .is_ok()
                } else {
                    false
                }
            };
            if updated {
                broadcast_gitforge_updated(&draft_ctx.ws_tx, &draft_ctx.ui_event_tx);
            }
        }
        WatchOutcome::Completed {
            cancelled: false,
            error: Some(err),
        }
        | WatchOutcome::Failed(err) => {
            let clean_err = redact_optional(&err, account_pat.as_deref());
            mark_run_failed_if_active(
                &draft_ctx.git_forge,
                &draft_ctx.draft_mu,
                &draft_ctx.ws_tx,
                &draft_ctx.ui_event_tx,
                &run_handle,
                &repo_id,
                number,
                &run_id,
                &clean_err,
            );
        }
        WatchOutcome::Completed {
            cancelled: false,
            error: None,
        } => {
            let raw_output = extract_review_session_output(
                &paths,
                settings_store.as_deref(),
                &live,
                &session_id,
                agent_type,
                &collector.assistant_text,
            );
            let parsed = parse_agent_review_output(&raw_output);
            let updated = {
                let _guard = lock_unpoisoned(&draft_ctx.draft_mu);
                if run_handle.is_cancelled() {
                    false
                } else {
                    match draft_ctx.git_forge.get_review_draft(&repo_id, number) {
                        Ok(Some(existing)) => {
                            let matches_active = existing.agent_run.as_ref().is_some_and(|r| {
                                r.run_id == run_id && r.status == PRAgentReviewStatus::Running
                            });
                            if matches_active {
                                let mut merged = merge_agent_review_into_draft(
                                    Some(&existing),
                                    &parsed,
                                    &head_sha,
                                    &file_patches,
                                );
                                if let Some(ref mut run) = merged.agent_run {
                                    run.status = PRAgentReviewStatus::Completed;
                                    run.session_id = session_id;
                                    run.finished_at = Some(now_epoch_ms());
                                    run.error.clear();
                                }
                                draft_ctx
                                    .git_forge
                                    .save_review_draft(&repo_id, number, merged)
                                    .is_ok()
                            } else {
                                false
                            }
                        }
                        _ => false,
                    }
                }
            };
            if updated {
                broadcast_gitforge_updated(&draft_ctx.ws_tx, &draft_ctx.ui_event_tx);
            }
        }
        WatchOutcome::CancelledByCaller => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn mark_run_failed_if_active(
    git_forge: &GitForgeManager,
    draft_mu: &Mutex<()>,
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
    run_handle: &ActivePrReviewRun,
    repo_id: &str,
    number: i64,
    run_id: &str,
    error: &str,
) {
    let updated = {
        let _guard = lock_unpoisoned(draft_mu);
        if !run_handle.is_cancelled()
            && let Ok(Some(mut draft)) = git_forge.get_review_draft(repo_id, number)
            && let Some(ref mut run) = draft.agent_run
            && run.run_id == run_id
            && run.status == PRAgentReviewStatus::Running
        {
            run.status = PRAgentReviewStatus::Failed;
            run.finished_at = Some(now_epoch_ms());
            run.error = error.to_string();
            git_forge.save_review_draft(repo_id, number, draft).is_ok()
        } else {
            false
        }
    };
    if updated {
        broadcast_gitforge_updated(ws_tx, ui_event_tx);
    }
}

fn extract_review_session_output(
    paths: &WorkspacePaths,
    settings_store: Option<&SettingsStore>,
    live: &RwLock<ServerLiveState>,
    session_id: &str,
    fallback_agent: AgentType,
    streamed_text: &str,
) -> String {
    let sid = session_id.trim();
    if sid.is_empty() {
        return String::new();
    }

    let (live_output, synth_summary) = {
        let guard = read_unpoisoned(live);
        let cached = guard
            .last_completed_outputs_raw
            .get(sid)
            .or_else(|| guard.last_completed_outputs.get(sid))
            .cloned();
        let summary = guard
            .synthetic_sessions
            .get(sid)
            .map(|s| s.summary.clone())
            .unwrap_or_default();
        (cached, summary)
    };
    if let Some(ref raw) = live_output {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !is_tool_only_message_content(trimmed) {
            return tail_chars(trimmed, MAX_PLANNING_OUTPUT_CHARS);
        }
    }

    let streamed_trimmed = streamed_text.trim();
    if !streamed_trimmed.is_empty() && !is_tool_only_message_content(streamed_trimmed) {
        return tail_chars(streamed_trimmed, MAX_PLANNING_OUTPUT_CHARS);
    }

    let session = load_merged_snapshot_blocking(paths, settings_store, live, now_epoch_ms())
        .ok()
        .and_then(|(meta, _)| meta.snapshot.sessions.into_iter().find(|s| s.id == sid))
        .unwrap_or_else(|| Session {
            id: sid.to_string(),
            agent_type: agent_type_from_session_id(sid).unwrap_or(fallback_agent),
            summary: synth_summary,
            ..Session::default()
        });
    let messages =
        load_session_messages_with_store(paths, &session, settings_store).unwrap_or_default();
    extract_latest_assistant_output_with_limit(
        None,
        &messages,
        &session.summary,
        MAX_PLANNING_OUTPUT_CHARS,
    )
}

fn lookup_account_pat(git_forge: &GitForgeManager, repo_id: &str) -> Option<String> {
    let account_id = git_forge
        .list_watched_repos()
        .into_iter()
        .find(|repo| repo.id == repo_id)
        .map(|repo| repo.account_id)?;
    let record = git_forge.get_account_record(&account_id).ok().flatten()?;
    let trimmed = record.token.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn make_pr_key(repo_id: &str, number: i64) -> String {
    format!("{}#{number}", repo_id.trim())
}

fn generate_run_id() -> String {
    let mut bytes = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut bytes);
    let seq = RUN_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("prrev-{hex}-{seq}")
}

fn focus_preset_key(preset: ReviewFocusPreset) -> &'static str {
    match preset {
        ReviewFocusPreset::BugsAndSecurity => "bugs_and_security",
        ReviewFocusPreset::MaintainabilityAndStyle => "maintainability_and_style",
        ReviewFocusPreset::TestsAndEdgeCases => "tests_and_edge_cases",
        ReviewFocusPreset::Custom => "custom",
    }
}

fn effective_pr_head_sha(detail: &PullRequestDetail) -> &str {
    detail
        .diff_refs
        .as_ref()
        .map(|refs| refs.head_sha.trim())
        .filter(|sha| !sha.is_empty())
        .unwrap_or_else(|| detail.summary.head_sha.trim())
}

fn format_review_session_title(
    number: i64,
    repo_full_name: &str,
    fallback_repo_id: &str,
) -> String {
    let repo_label = {
        let trimmed = repo_full_name.trim();
        if trimmed.is_empty() {
            fallback_repo_id.trim()
        } else {
            trimmed
        }
    };
    let raw = format!("Review PR #{number} · {repo_label}").replace('\0', "");
    let mut chars = raw.chars();
    let mut out: String = chars
        .by_ref()
        .take(MAX_SESSION_TITLE_CHARS.saturating_sub(1))
        .collect();
    match chars.next() {
        None => raw,
        Some(ch) => {
            if chars.next().is_none() {
                out.push(ch);
            } else {
                out.push('…');
            }
            out
        }
    }
}

fn redact_optional(message: &str, secret: Option<&str>) -> String {
    match secret.filter(|s| !s.is_empty()) {
        Some(tok) => redact_token(message, tok),
        None => message.to_string(),
    }
}

fn resolve_diff_only_workspace(paths: &WorkspacePaths) -> String {
    let primary = paths
        .hub_db
        .parent()
        .map(|dir| dir.join("pr-review-workspace"));
    let chosen = primary
        .filter(|dir| fs::create_dir_all(dir).is_ok())
        .or_else(|| {
            let tmp = std::env::temp_dir().join("agent-desk-pr-review");
            fs::create_dir_all(&tmp).ok().map(|()| tmp)
        })
        .unwrap_or_else(std::env::temp_dir);
    canonicalize_best_effort(&chosen)
        .to_string_lossy()
        .into_owned()
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn broadcast_gitforge_updated(
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
) {
    let _ = ws_tx.send(WsServerMessage::GitForgeUpdated);
    emit_ui_event_to(ui_event_tx, ServerUiEvent::GitForgeUpdated);
}

fn remove_active_run(
    active_runs: &Mutex<HashMap<String, Arc<ActivePrReviewRun>>>,
    pr_key: &str,
    run_id: &str,
) {
    let mut guard = lock_unpoisoned(active_runs);
    if guard
        .get(pr_key)
        .is_some_and(|entry| entry.run_id == run_id)
    {
        guard.remove(pr_key);
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Condvar, Mutex, RwLock, mpsc};
    use std::time::{Duration, Instant};

    use agent_desk_core::acp::{AcpConfig, AcpStarter, AcpTransport, AgentRuntime};
    use agent_desk_core::coding_agents::CodingAgentSettings;
    use agent_desk_core::gitforge::{
        GitForgeError, GitForgeHttpRequest, GitForgeHttpResponse, GitForgeHttpTransport,
        GitForgeManager, GitForgeStore, LocalRemote, NoopGitForgeNotifier,
        PRAgentReviewContextMode, PRAgentReviewRun, PRAgentReviewStatus, PRDraftComment,
        PRDraftCommentSource, PRDraftSeverity, PRReviewDraft, PRReviewVerdict, ReviewLineSide,
    };
    use agent_desk_core::metadata::{TitleOverride, read_state_overrides};
    use agent_desk_core::models::{AgentType, CoreError, Project};
    use agent_desk_core::projects::upsert_project;
    use agent_desk_core::review_prompt::ReviewFocusPreset;
    use agent_desk_core::settings_store::SettingsStore;
    use agent_desk_core::workspace::WorkspacePaths;
    use agent_desk_core::worktree::{PR_REVIEW_WORKTREE_PREFIX, WORKTREE_DIR_NAME};
    use serde_json::{Value, json};
    use tokio::sync::{broadcast, watch};

    use super::*;
    use crate::hook_bridge::HookBridge;
    use crate::live::{ServerLiveState, WsServerMessage};
    use crate::routes::{ServerUiEvent, now_epoch_ms};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-desk-pr-review-runner-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[derive(Default)]
    struct PipeState {
        buf: VecDeque<u8>,
        closed: bool,
    }

    #[derive(Clone)]
    struct PipeEnd(Arc<(Mutex<PipeState>, Condvar)>);

    impl PipeEnd {
        fn pair() -> (Self, Self) {
            let shared = Arc::new((Mutex::new(PipeState::default()), Condvar::new()));
            (Self(Arc::clone(&shared)), Self(shared))
        }
    }

    impl Read for PipeEnd {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let (m, cv) = &*self.0;
            let mut st = m.lock().unwrap();
            while st.buf.is_empty() {
                if st.closed {
                    return Ok(0);
                }
                st = cv.wait(st).unwrap();
            }
            let n = out.len().min(st.buf.len());
            for slot in out.iter_mut().take(n) {
                *slot = st.buf.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    impl Write for PipeEnd {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            let (m, cv) = &*self.0;
            let mut st = m.lock().unwrap();
            if st.closed {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "closed",
                ));
            }
            st.buf.extend(data);
            cv.notify_all();
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Drop for PipeEnd {
        fn drop(&mut self) {
            let (m, cv) = &*self.0;
            m.lock().unwrap().closed = true;
            cv.notify_all();
        }
    }

    struct ScriptedReviewStarter {
        session_id: String,
        reply_text: String,
        fail_create_error: Option<String>,
        wait_for_cancel: bool,
        seen_cwds: Arc<Mutex<Vec<String>>>,
        seen_prompts: Arc<Mutex<Vec<String>>>,
        saw_cancel: Arc<AtomicBool>,
        prompt_started: Arc<AtomicBool>,
        cancel_release: Arc<(Mutex<bool>, Condvar)>,
    }

    impl ScriptedReviewStarter {
        fn reply(session_id: &str, reply_text: &str) -> Self {
            Self {
                session_id: session_id.to_string(),
                reply_text: reply_text.to_string(),
                fail_create_error: None,
                wait_for_cancel: false,
                seen_cwds: Arc::new(Mutex::new(Vec::new())),
                seen_prompts: Arc::new(Mutex::new(Vec::new())),
                saw_cancel: Arc::new(AtomicBool::new(false)),
                prompt_started: Arc::new(AtomicBool::new(false)),
                cancel_release: Arc::new((Mutex::new(false), Condvar::new())),
            }
        }

        fn fail_create(error: &str) -> Self {
            Self {
                fail_create_error: Some(error.to_string()),
                ..Self::reply("unused", "")
            }
        }

        fn blocking_until_cancel(session_id: &str) -> Self {
            Self {
                wait_for_cancel: true,
                ..Self::reply(session_id, "should not be used")
            }
        }
    }

    impl AcpStarter for ScriptedReviewStarter {
        fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
            let (c2s_r, c2s_w) = PipeEnd::pair();
            let (s2c_r, s2c_w) = PipeEnd::pair();
            let c2s_ctrl = Arc::clone(&c2s_w.0);
            let s2c_ctrl = Arc::clone(&s2c_w.0);
            let sid = self.session_id.clone();
            let reply_text = self.reply_text.clone();
            let fail_create_error = self.fail_create_error.clone();
            let wait_for_cancel = self.wait_for_cancel;
            let seen_cwds = Arc::clone(&self.seen_cwds);
            let seen_prompts = Arc::clone(&self.seen_prompts);
            let saw_cancel = Arc::clone(&self.saw_cancel);
            let prompt_started = Arc::clone(&self.prompt_started);
            let cancel_release = Arc::clone(&self.cancel_release);
            let cancel_release_shutdown = Arc::clone(&self.cancel_release);
            let s2c_w = Arc::new(Mutex::new(s2c_w));

            let handle = std::thread::spawn(move || {
                let mut reader = BufReader::new(c2s_r);
                let mut line = String::new();
                let mut prompt_workers = Vec::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    let Ok(val) = serde_json::from_str::<Value>(&line) else {
                        line.clear();
                        continue;
                    };
                    line.clear();
                    let method = val.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    let send_json = |w: &Arc<Mutex<PipeEnd>>, v: &Value| {
                        let mut raw = serde_json::to_vec(v).unwrap();
                        raw.push(b'\n');
                        let _ = w.lock().unwrap().write_all(&raw);
                    };

                    if method == "session/cancel" {
                        saw_cancel.store(true, Ordering::SeqCst);
                        let (m, cv) = &*cancel_release;
                        *m.lock().unwrap() = true;
                        cv.notify_all();
                        continue;
                    }

                    let Some(id) = val.get("id").cloned() else {
                        continue;
                    };

                    match method {
                        "initialize" => send_json(
                            &s2c_w,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 1 }
                            }),
                        ),
                        "session/new" => {
                            if let Some(cwd) = val.pointer("/params/cwd").and_then(|v| v.as_str()) {
                                seen_cwds.lock().unwrap().push(cwd.to_string());
                            }
                            if let Some(ref err_msg) = fail_create_error {
                                send_json(
                                    &s2c_w,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": { "code": -32000, "message": err_msg }
                                    }),
                                );
                            } else {
                                send_json(
                                    &s2c_w,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": { "sessionId": sid }
                                    }),
                                );
                            }
                        }
                        "session/prompt" => {
                            let prompt = val
                                .pointer("/params/prompt/0/text")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            seen_prompts.lock().unwrap().push(prompt);
                            prompt_started.store(true, Ordering::SeqCst);

                            if wait_for_cancel {
                                let writer = Arc::clone(&s2c_w);
                                let release = Arc::clone(&cancel_release);
                                prompt_workers.push(std::thread::spawn(move || {
                                    let (m, cv) = &*release;
                                    let mut done = m.lock().unwrap();
                                    let deadline = Instant::now() + Duration::from_secs(5);
                                    while !*done {
                                        let now = Instant::now();
                                        if now >= deadline {
                                            break;
                                        }
                                        let (next, _) = cv
                                            .wait_timeout(
                                                done,
                                                deadline.saturating_duration_since(now),
                                            )
                                            .unwrap();
                                        done = next;
                                    }
                                    let mut raw = serde_json::to_vec(&json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": { "stopReason": "cancelled" }
                                    }))
                                    .unwrap();
                                    raw.push(b'\n');
                                    let _ = writer.lock().unwrap().write_all(&raw);
                                }));
                            } else {
                                send_json(
                                    &s2c_w,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "method": "session/update",
                                        "params": {
                                            "sessionId": sid,
                                            "update": {
                                                "sessionUpdate": "agent_message_chunk",
                                                "content": { "type": "text", "text": reply_text }
                                            }
                                        }
                                    }),
                                );
                                send_json(
                                    &s2c_w,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": { "stopReason": "end_turn" }
                                    }),
                                );
                            }
                        }
                        _ => send_json(
                            &s2c_w,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {}
                            }),
                        ),
                    }
                }
                for worker in prompt_workers {
                    let _ = worker.join();
                }
            });

            Ok(AcpTransport {
                stdin: Box::new(c2s_w),
                stdout: Box::new(s2c_r),
                stderr: None,
                pid: None,
                shutdown: Box::new(move || {
                    {
                        let (m, cv) = &*cancel_release_shutdown;
                        *m.lock().unwrap() = true;
                        cv.notify_all();
                    }
                    for ctrl in [c2s_ctrl, s2c_ctrl] {
                        let (m, cv) = &*ctrl;
                        m.lock().unwrap().closed = true;
                        cv.notify_all();
                    }
                    let _ = handle.join();
                }),
            })
        }
    }

    struct MockGitHubTransport;

    impl GitForgeHttpTransport for MockGitHubTransport {
        fn send(&self, req: GitForgeHttpRequest) -> Result<GitForgeHttpResponse, GitForgeError> {
            let ok = |body: &str| GitForgeHttpResponse {
                status: 200,
                headers: HashMap::new(),
                body: body.as_bytes().to_vec(),
            };
            if req.url.ends_with("/user") {
                return Ok(ok(r#"{"login":"reviewer","avatar_url":""}"#));
            }
            if req.url.ends_with("/repos/acme/app/pulls/7") {
                return Ok(ok(r#"{
                    "number":7,
                    "title":"Add greeting",
                    "body":"Implements greet helper",
                    "state":"open",
                    "draft":false,
                    "html_url":"https://github.com/acme/app/pull/7",
                    "user":{"login":"alice"},
                    "head":{"ref":"feat/greet","sha":"deadbeef12345678"},
                    "base":{"ref":"main","sha":"1111111111111111"},
                    "created_at":"2026-12-20T00:00:00Z",
                    "updated_at":"2026-12-20T01:00:00Z"
                }"#));
            }
            if req.url.contains("/pulls/7/commits") {
                return Ok(ok("[]"));
            }
            if req.url.contains("/pulls/7/files") {
                return Ok(ok(r#"[{
                    "filename":"src/lib.rs",
                    "status":"modified",
                    "additions":2,
                    "deletions":1,
                    "patch":"@@ -1,3 +1,4 @@\n fn greet() {\n-    println!(\"old\");\n+    println!(\"new\");\n+    println!(\"extra\");\n }"
                }]"#));
            }
            if req.url.contains("/issues/7/comments") {
                return Ok(ok("[]"));
            }
            if req.url.contains("/pulls/7/reviews") {
                return Ok(ok("[]"));
            }
            if req.url.contains("/check-runs") {
                return Ok(ok(r#"{"check_runs":[]}"#));
            }
            if req.url.ends_with("/status") {
                return Ok(ok(r#"{"statuses":[]}"#));
            }
            if req.url.ends_with("/repos/acme/app") {
                return Ok(ok(
                    r#"{"full_name":"acme/app","allow_merge_commit":true,"allow_squash_merge":true,"allow_rebase_merge":true}"#,
                ));
            }
            Ok(GitForgeHttpResponse {
                status: 404,
                headers: HashMap::new(),
                body: b"not found".to_vec(),
            })
        }
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn setup_local_repo_with_pr_ref(temp: &Path, seed_pr7_ref: bool) -> PathBuf {
        let bare = temp.join("remote.git");
        fs::create_dir_all(&bare).unwrap();
        git_in(&bare, &["init", "--bare", "-b", "main"]);

        let repo = temp.join("acme-app");
        fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-b", "main"]);
        git_in(&repo, &["config", "user.email", "test@agent-desk.local"]);
        git_in(&repo, &["config", "user.name", "Agent Desk Test"]);
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(
            repo.join("src/lib.rs"),
            "fn greet() {\n    println!(\"old\");\n}\n",
        )
        .unwrap();
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-m", "initial"]);
        git_in(&repo, &["remote", "add", "origin", &bare.to_string_lossy()]);
        git_in(&repo, &["push", "-u", "origin", "main"]);

        if seed_pr7_ref {
            let seed = temp.join("seed");
            let clone_out = Command::new("git")
                .args(["clone", &bare.to_string_lossy(), &seed.to_string_lossy()])
                .output()
                .expect("clone bare remote");
            assert!(clone_out.status.success());
            git_in(&seed, &["config", "user.email", "seed@agent-desk.local"]);
            git_in(&seed, &["config", "user.name", "Seed"]);
            git_in(&seed, &["checkout", "-b", "feat/greet"]);
            fs::write(
                seed.join("src/lib.rs"),
                "fn greet() {\n    println!(\"new\");\n    println!(\"extra\");\n}\n",
            )
            .unwrap();
            git_in(&seed, &["add", "."]);
            git_in(&seed, &["commit", "-m", "pr 7"]);
            git_in(&seed, &["push", "origin", "HEAD:refs/pull/7/head"]);
        }

        repo
    }

    struct Harness {
        _temp: TempDir,
        runner: PrAgentReviewRunner,
        git_forge: Arc<GitForgeManager>,
        acp: Arc<AgentRuntime>,
        store: Arc<SettingsStore>,
        live: Arc<RwLock<ServerLiveState>>,
        paths: WorkspacePaths,
        ws_rx: broadcast::Receiver<WsServerMessage>,
        ui_rx: mpsc::Receiver<ServerUiEvent>,
        repo_id: String,
        pat: String,
        _bridge_stop: watch::Sender<bool>,
    }

    fn build_harness(
        label: &str,
        starter: Arc<ScriptedReviewStarter>,
        local_repo: Option<PathBuf>,
    ) -> Harness {
        let temp = TempDir::new(label);
        let paths = WorkspacePaths::from_home(temp.path());
        let state_db = temp.path().join(".agent-desk").join("state.db");
        let store = Arc::new(SettingsStore::open(state_db).unwrap());
        let pat = "ghp_super_secret_pat_12345".to_string();

        let local_remotes = local_repo.clone().map(|repo_path| {
            let cb: agent_desk_core::gitforge::LocalRemotesCallback = Arc::new(move || {
                vec![LocalRemote {
                    host: "github.com".to_string(),
                    full_name: "acme/app".to_string(),
                    project_name: "acme-app".to_string(),
                    repo_path: repo_path.to_string_lossy().into_owned(),
                }]
            });
            cb
        });

        let gf_store = GitForgeStore::new(paths.hub_db.clone(), Arc::clone(&store));
        let git_forge = Arc::new(GitForgeManager::new(
            gf_store,
            Arc::new(MockGitHubTransport),
            Arc::new(NoopGitForgeNotifier),
            local_remotes,
        ));
        let acc = git_forge
            .add_account(
                agent_desk_core::gitforge::GitProvider::Github,
                "GH",
                "https://api.github.com",
                &pat,
            )
            .unwrap();
        let watched = git_forge
            .add_watched_repo(&acc.id, "acme/app", false)
            .unwrap();

        let (acp, acp_rx) = AgentRuntime::new(AcpConfig {
            home_dir: Some(temp.path().to_path_buf()),
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            agent_type: AgentType::Antigravity,
            starter,
        });
        acp.attach_settings_store(Arc::clone(&store));
        let acp = Arc::new(acp);

        let live = Arc::new(RwLock::new(ServerLiveState::default()));
        let (ws_tx, ws_rx) = broadcast::channel(64);
        let (ui_tx, ui_rx) = mpsc::channel();
        let ui_event_tx = Arc::new(Mutex::new(vec![ui_tx]));
        let hook_bridge = Arc::new(HookBridge::new(false));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let live_for_ev = Arc::clone(&live);
        let shutdown_for_ev = shutdown_rx.clone();
        std::thread::spawn(move || {
            while let Ok(ev) = acp_rx.recv() {
                if *shutdown_for_ev.borrow() {
                    break;
                }
                live_for_ev
                    .write()
                    .unwrap()
                    .apply_acp_event(&ev, now_epoch_ms());
            }
        });

        let runner = PrAgentReviewRunner::new(PrAgentReviewRunnerConfig {
            git_forge: Arc::clone(&git_forge),
            acp: Arc::clone(&acp),
            live: Arc::clone(&live),
            paths: paths.clone(),
            settings_store: Some(Arc::clone(&store)),
            hook_bridge,
            ws_tx,
            ui_event_tx,
            shutdown_rx,
        });

        Harness {
            _temp: temp,
            runner,
            git_forge,
            acp,
            store,
            live,
            paths,
            ws_rx,
            ui_rx,
            repo_id: watched.id,
            pat,
            _bridge_stop: shutdown_tx,
        }
    }

    fn wait_for_draft(
        git_forge: &GitForgeManager,
        repo_id: &str,
        number: i64,
        pred: impl Fn(&PRReviewDraft) -> bool,
    ) -> PRReviewDraft {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(draft) = git_forge.get_review_draft(repo_id, number).unwrap()
                && pred(&draft)
            {
                return draft;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for expected draft state: {:?}",
                git_forge.get_review_draft(repo_id, number).unwrap()
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn count_gitforge_ws_events(rx: &mut broadcast::Receiver<WsServerMessage>) -> usize {
        let mut count = 0;
        while let Ok(msg) = rx.try_recv() {
            if matches!(msg, WsServerMessage::GitForgeUpdated) {
                count += 1;
            }
        }
        count
    }

    fn count_gitforge_ui_events(rx: &mpsc::Receiver<ServerUiEvent>) -> usize {
        let mut count = 0;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, ServerUiEvent::GitForgeUpdated) {
                count += 1;
            }
        }
        count
    }

    fn seed_human_draft(h: &Harness) {
        h.git_forge
            .save_review_draft(
                &h.repo_id,
                7,
                PRReviewDraft {
                    head_sha: "oldsha".to_string(),
                    verdict: PRReviewVerdict::Comment,
                    overall_body: "Human draft note".to_string(),
                    comments: vec![PRDraftComment {
                        id: "human-1".to_string(),
                        file_path: "src/lib.rs".to_string(),
                        old_path: String::new(),
                        line: 2,
                        side: ReviewLineSide::New,
                        body: "Keep this human comment".to_string(),
                        source: PRDraftCommentSource::Human,
                        severity: PRDraftSeverity::Info,
                        included: true,
                        out_of_diff: false,
                        created_at: 100,
                    }],
                    agent_run: None,
                    updated_at: 100,
                },
            )
            .unwrap();
    }

    #[test]
    fn worktree_mode_merges_findings_preserves_human_comments_sets_title_and_cleans_up() {
        let repo_root_temp = TempDir::new("wt-repo");
        let repo_root = setup_local_repo_with_pr_ref(repo_root_temp.path(), true);
        let reply = concat!(
            "Review complete.\n",
            "```json\n",
            r#"{"summary":"Looks mostly good","suggestedVerdict":"request_changes","comments":["#,
            r#"{"filePath":"src/lib.rs","line":3,"side":"new","severity":"warning","body":"Check extra print"},"#,
            r#"{"filePath":"src/lib.rs","line":99,"side":"new","severity":"suggestion","body":"Outside hunk"}"#,
            "]}\n```"
        );
        let starter = Arc::new(ScriptedReviewStarter::reply("sess-wt-1", reply));
        let mut h = build_harness("wt-ok", Arc::clone(&starter), Some(repo_root.clone()));
        seed_human_draft(&h);

        let initial = h
            .runner
            .start_agent_review(
                &h.repo_id,
                7,
                PRAgentReviewRequest {
                    agent_type: Some("antigravity".to_string()),
                    model: None,
                    focus_preset: ReviewFocusPreset::BugsAndSecurity,
                    extra_instructions: Some("Check println usage".to_string()),
                },
            )
            .unwrap();
        let initial_run = initial.agent_run.unwrap();
        assert_eq!(initial_run.status, PRAgentReviewStatus::Running);
        assert_eq!(initial_run.context_mode, PRAgentReviewContextMode::Worktree);
        assert_eq!(initial_run.focus_preset, "bugs_and_security");

        let finished = wait_for_draft(&h.git_forge, &h.repo_id, 7, |d| {
            d.agent_run
                .as_ref()
                .is_some_and(|r| r.status == PRAgentReviewStatus::Completed)
        });
        let run = finished.agent_run.as_ref().unwrap();
        assert_eq!(run.session_id, "sess-wt-1");
        assert!(run.finished_at.is_some());
        assert_eq!(run.error, "");
        assert_eq!(finished.verdict, PRReviewVerdict::RequestChanges);
        assert_eq!(finished.comments.len(), 3);
        assert!(
            finished
                .comments
                .iter()
                .any(|c| c.id == "human-1" && c.source == PRDraftCommentSource::Human)
        );
        let in_diff = finished
            .comments
            .iter()
            .find(|c| c.body == "Check extra print")
            .unwrap();
        assert_eq!(in_diff.source, PRDraftCommentSource::Agent);
        assert!(!in_diff.out_of_diff);
        let out_of_diff = finished
            .comments
            .iter()
            .find(|c| c.body == "Outside hunk")
            .unwrap();
        assert!(out_of_diff.out_of_diff);

        let cwds = starter.seen_cwds.lock().unwrap().clone();
        assert_eq!(cwds.len(), 1);
        assert!(cwds[0].contains(&format!("{WORKTREE_DIR_NAME}/{PR_REVIEW_WORKTREE_PREFIX}")));

        let expected_wt = repo_root
            .join(WORKTREE_DIR_NAME)
            .join(format!("{PR_REVIEW_WORKTREE_PREFIX}{}", run.run_id));
        assert!(!expected_wt.exists(), "temporary worktree must be removed");
        assert!(!h.runner.has_active_run(&h.repo_id, 7));

        let (overrides, _) = read_state_overrides(&h.store).unwrap();
        assert_eq!(
            overrides.session_titles.get("sess-wt-1"),
            Some(&TitleOverride::Set("Review PR #7 · acme/app".to_string()))
        );

        let branch = git_in(&repo_root, &["rev-parse", "--abbrev-ref", "HEAD"]);
        assert_eq!(branch, "main");
        assert!(count_gitforge_ws_events(&mut h.ws_rx) >= 2);
        assert!(count_gitforge_ui_events(&h.ui_rx) >= 2);

        h.acp.shutdown();
    }

    #[test]
    fn diff_only_fallback_handles_missing_local_repo_failed_worktree_and_invalid_json_output() {
        // Subcase A: no local repo -> diff_only + invalid JSON falls back into overall_body.
        let starter_a = Arc::new(ScriptedReviewStarter::reply(
            "sess-diff-a",
            "Plain text review with no JSON block",
        ));
        let h_a = build_harness("diff-a", Arc::clone(&starter_a), None);
        let initial_a = h_a
            .runner
            .start_agent_review(
                &h_a.repo_id,
                7,
                PRAgentReviewRequest {
                    focus_preset: ReviewFocusPreset::TestsAndEdgeCases,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            initial_a.agent_run.as_ref().unwrap().context_mode,
            PRAgentReviewContextMode::DiffOnly
        );

        let finished_a = wait_for_draft(&h_a.git_forge, &h_a.repo_id, 7, |d| {
            d.agent_run
                .as_ref()
                .is_some_and(|r| r.status == PRAgentReviewStatus::Completed)
        });
        assert_eq!(
            finished_a.overall_body,
            "Plain text review with no JSON block"
        );
        assert!(finished_a.comments.is_empty());
        let prompts_a = starter_a.seen_prompts.lock().unwrap().clone();
        assert!(prompts_a[0].contains("diff_only"));
        assert!(prompts_a[0].contains("println!"));
        h_a.acp.shutdown();

        // Subcase B: local repo exists but lacks refs/pull/7/head -> falls back cleanly to diff_only.
        let repo_root_temp = TempDir::new("diff-b-repo");
        let repo_root = setup_local_repo_with_pr_ref(repo_root_temp.path(), false);
        let starter_b = Arc::new(ScriptedReviewStarter::reply(
            "sess-diff-b",
            "```json\n{\"summary\":\"Fallback ok\",\"suggestedVerdict\":\"approve\",\"comments\":[]}\n```",
        ));
        let h_b = build_harness("diff-b", Arc::clone(&starter_b), Some(repo_root.clone()));
        let initial_b = h_b
            .runner
            .start_agent_review(&h_b.repo_id, 7, PRAgentReviewRequest::default())
            .unwrap();
        assert_eq!(
            initial_b.agent_run.as_ref().unwrap().context_mode,
            PRAgentReviewContextMode::DiffOnly
        );

        let finished_b = wait_for_draft(&h_b.git_forge, &h_b.repo_id, 7, |d| {
            d.agent_run
                .as_ref()
                .is_some_and(|r| r.status == PRAgentReviewStatus::Completed)
        });
        assert_eq!(finished_b.overall_body, "Fallback ok");
        assert_eq!(finished_b.verdict, PRReviewVerdict::Approve);
        assert!(
            !finished_b
                .agent_run
                .as_ref()
                .unwrap()
                .error
                .contains(&h_b.pat)
        );
        let cwds_b = starter_b.seen_cwds.lock().unwrap().clone();
        assert!(!cwds_b[0].contains(PR_REVIEW_WORKTREE_PREFIX));
        h_b.acp.shutdown();
    }

    #[test]
    fn conflict_guard_and_agent_validation_reject_duplicate_disabled_and_unavailable_agents() {
        let starter = Arc::new(ScriptedReviewStarter::blocking_until_cancel("sess-dup-1"));
        let h = build_harness("conflict", Arc::clone(&starter), None);

        // Unknown agent rejected.
        assert!(matches!(
            h.runner.start_agent_review(
                &h.repo_id,
                7,
                PRAgentReviewRequest {
                    agent_type: Some("mystery-agent".to_string()),
                    ..Default::default()
                },
            ),
            Err(GitForgeError::InvalidInput(_))
        ));

        // Unavailable agent rejected (harness only enables Antigravity).
        assert!(matches!(
            h.runner.start_agent_review(
                &h.repo_id,
                7,
                PRAgentReviewRequest {
                    agent_type: Some("opencode".to_string()),
                    ..Default::default()
                },
            ),
            Err(GitForgeError::InvalidInput(_))
        ));

        // Disabled agent rejected.
        h.live
            .write()
            .unwrap()
            .apply_coding_agent_settings(CodingAgentSettings {
                default_agent: AgentType::OpenCode,
                disabled_agents: vec![AgentType::Antigravity],
                ..Default::default()
            });
        assert!(matches!(
            h.runner.start_agent_review(
                &h.repo_id,
                7,
                PRAgentReviewRequest {
                    agent_type: Some("antigravity".to_string()),
                    ..Default::default()
                },
            ),
            Err(GitForgeError::InvalidInput(_))
        ));

        // Re-enable Antigravity and verify duplicate run conflict.
        h.live
            .write()
            .unwrap()
            .apply_coding_agent_settings(CodingAgentSettings::default());
        h.runner
            .start_agent_review(&h.repo_id, 7, PRAgentReviewRequest::default())
            .unwrap();
        assert!(matches!(
            h.runner
                .start_agent_review(&h.repo_id, 7, PRAgentReviewRequest::default()),
            Err(GitForgeError::Conflict(_))
        ));

        let _ = h.runner.cancel_agent_review(&h.repo_id, 7);
        h.acp.shutdown();
    }

    #[test]
    fn cancel_agent_review_stops_session_removes_worktree_marks_cancelled_and_broadcasts() {
        let repo_root_temp = TempDir::new("cancel-repo");
        let repo_root = setup_local_repo_with_pr_ref(repo_root_temp.path(), true);
        let starter = Arc::new(ScriptedReviewStarter::blocking_until_cancel(
            "sess-cancel-1",
        ));
        let mut h = build_harness("cancel", Arc::clone(&starter), Some(repo_root.clone()));

        let initial = h
            .runner
            .start_agent_review(&h.repo_id, 7, PRAgentReviewRequest::default())
            .unwrap();
        let run_id = initial.agent_run.unwrap().run_id;
        let wt_path = repo_root
            .join(WORKTREE_DIR_NAME)
            .join(format!("{PR_REVIEW_WORKTREE_PREFIX}{run_id}"));
        assert!(wt_path.exists());

        let deadline = Instant::now() + Duration::from_secs(5);
        while !starter.prompt_started.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "prompt never started");
            std::thread::sleep(Duration::from_millis(10));
        }

        let cancelled = h.runner.cancel_agent_review(&h.repo_id, 7).unwrap();
        let run = cancelled.agent_run.unwrap();
        assert_eq!(run.status, PRAgentReviewStatus::Cancelled);
        assert!(run.finished_at.is_some());
        assert!(!wt_path.exists(), "worktree must be removed on cancel");
        let cancel_deadline = Instant::now() + Duration::from_secs(2);
        while !starter.saw_cancel.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < cancel_deadline,
                "expected session/cancel notification"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!h.runner.has_active_run(&h.repo_id, 7));

        // Ensure watcher does not overwrite Cancelled.
        std::thread::sleep(Duration::from_millis(120));
        let persisted = h
            .git_forge
            .get_review_draft(&h.repo_id, 7)
            .unwrap()
            .unwrap();
        assert_eq!(
            persisted.agent_run.unwrap().status,
            PRAgentReviewStatus::Cancelled
        );

        assert!(matches!(
            h.runner.cancel_agent_review(&h.repo_id, 7),
            Err(GitForgeError::NotFound(_))
        ));
        assert!(count_gitforge_ws_events(&mut h.ws_rx) >= 2);
        assert!(count_gitforge_ui_events(&h.ui_rx) >= 2);
        h.acp.shutdown();
    }

    #[test]
    fn on_create_failed_cleans_up_worktree_redacts_secret_and_marks_failed() {
        let repo_root_temp = TempDir::new("fail-repo");
        let repo_root = setup_local_repo_with_pr_ref(repo_root_temp.path(), true);
        let starter = Arc::new(ScriptedReviewStarter::fail_create(
            "boom with ghp_super_secret_pat_12345 leaked",
        ));
        let h = build_harness("create-fail", Arc::clone(&starter), Some(repo_root.clone()));

        let initial = h
            .runner
            .start_agent_review(&h.repo_id, 7, PRAgentReviewRequest::default())
            .unwrap();
        let run_id = initial.agent_run.unwrap().run_id;
        let wt_path = repo_root
            .join(WORKTREE_DIR_NAME)
            .join(format!("{PR_REVIEW_WORKTREE_PREFIX}{run_id}"));

        let failed = wait_for_draft(&h.git_forge, &h.repo_id, 7, |d| {
            d.agent_run
                .as_ref()
                .is_some_and(|r| r.status == PRAgentReviewStatus::Failed)
        });
        let run = failed.agent_run.unwrap();
        assert!(run.finished_at.is_some());
        assert!(!run.error.contains(&h.pat));
        assert!(run.error.contains("[REDACTED]"));
        assert!(!wt_path.exists());
        assert!(!h.runner.has_active_run(&h.repo_id, 7));
        h.acp.shutdown();
    }

    #[test]
    fn startup_sweep_removes_stale_worktrees_and_marks_orphaned_running_drafts_failed() {
        let repo_root_temp = TempDir::new("sweep-repo");
        let repo_root = setup_local_repo_with_pr_ref(repo_root_temp.path(), false);
        let wt_dir = repo_root.join(WORKTREE_DIR_NAME);
        let stale_pr_wt = wt_dir.join(format!("{PR_REVIEW_WORKTREE_PREFIX}stale-1"));
        let session_wt = wt_dir.join("ad-session-keep-1");
        fs::create_dir_all(&stale_pr_wt).unwrap();
        fs::create_dir_all(&session_wt).unwrap();

        let starter = Arc::new(ScriptedReviewStarter::reply("unused", ""));
        let mut h = build_harness("sweep", starter, Some(repo_root.clone()));

        upsert_project(
            &h.store,
            &h.paths,
            Project {
                name: "acme-app".to_string(),
                path: repo_root.to_string_lossy().into_owned(),
                ..Project::default()
            },
            now_epoch_ms(),
        )
        .unwrap();

        // Orphaned Running draft (session not active) -> Failed("Interrupted by server restart").
        h.git_forge
            .save_review_draft(
                &h.repo_id,
                7,
                PRReviewDraft {
                    agent_run: Some(PRAgentReviewRun {
                        run_id: "orphan-run".to_string(),
                        status: PRAgentReviewStatus::Running,
                        session_id: "dead-session".to_string(),
                        started_at: 100,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();

        // Active Running draft (session still streaming) -> untouched.
        h.live.write().unwrap().streaming_turns.insert(
            "live-session".to_string(),
            crate::live::ServerStreamingTurn {
                session_id: "live-session".to_string(),
                ..Default::default()
            },
        );
        h.git_forge
            .save_review_draft(
                &h.repo_id,
                8,
                PRReviewDraft {
                    agent_run: Some(PRAgentReviewRun {
                        run_id: "live-run".to_string(),
                        status: PRAgentReviewStatus::Running,
                        session_id: "live-session".to_string(),
                        started_at: 200,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();

        // Completed draft -> untouched.
        h.git_forge
            .save_review_draft(
                &h.repo_id,
                9,
                PRReviewDraft {
                    agent_run: Some(PRAgentReviewRun {
                        run_id: "done-run".to_string(),
                        status: PRAgentReviewStatus::Completed,
                        session_id: "done-session".to_string(),
                        started_at: 300,
                        finished_at: Some(400),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();

        let report = h.runner.run_startup_sweep();
        assert_eq!(report.swept_worktrees, 1);
        assert_eq!(report.marked_failed_drafts, 1);
        assert!(!stale_pr_wt.exists());
        assert!(session_wt.exists());

        let orphan = h
            .git_forge
            .get_review_draft(&h.repo_id, 7)
            .unwrap()
            .unwrap();
        let orphan_run = orphan.agent_run.unwrap();
        assert_eq!(orphan_run.status, PRAgentReviewStatus::Failed);
        assert_eq!(orphan_run.error, "Interrupted by server restart");
        assert!(orphan_run.finished_at.is_some());

        let active = h
            .git_forge
            .get_review_draft(&h.repo_id, 8)
            .unwrap()
            .unwrap();
        assert_eq!(
            active.agent_run.unwrap().status,
            PRAgentReviewStatus::Running
        );

        let done = h
            .git_forge
            .get_review_draft(&h.repo_id, 9)
            .unwrap()
            .unwrap();
        assert_eq!(
            done.agent_run.unwrap().status,
            PRAgentReviewStatus::Completed
        );

        assert!(count_gitforge_ws_events(&mut h.ws_rx) >= 1);
        assert!(count_gitforge_ui_events(&h.ui_rx) >= 1);
        h.acp.shutdown();
    }
}
