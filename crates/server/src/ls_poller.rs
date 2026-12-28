//! Background Antigravity Language Server permission interaction poller and targeted resolver.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use agent_desk_core::acp::{AcpEvent, PendingPermissionInfo};
use agent_desk_core::antigravity_ls::{
    LsPermissionTarget, LsResolveError, WaitingInteraction, format_ls_permission_id,
    inspect_waiting_interaction_direct, invalidate_waiting_cache, is_ls_permission_id,
    parse_ls_permission_id, resolve_targeted_interaction_direct,
};
use agent_desk_core::auto_approve::{
    AutoApproveConfig, AutoApproveManager, AutoApproveVerdict, evaluate_auto_approve,
};
use agent_desk_core::handoff::{load_all_session_agent_meta, load_effective_session_agent_meta};
use agent_desk_core::models::{AgentType, SessionStatus};
use agent_desk_core::notifications::{NewNotificationInput, NotificationKind};
use agent_desk_core::questions::AskQuestionAnswer;
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::workspace::WorkspacePaths;
use tokio::sync::broadcast;

use crate::hook_bridge::{HOOK_PERM_ID_PREFIX, HookBridge};
use crate::live::{ServerLiveState, WsServerMessage};
use crate::notifications::{
    ServerNotificationHub, build_permission_notification_input, build_session_notification_input,
};
use crate::routes::{
    ServerUiEvent, emit_metadata_resync_parts, emit_ui_event_to, load_merged_snapshot_blocking,
};

/// Default interval between background LS permission polls (2 seconds).
pub const DEFAULT_LS_POLL_INTERVAL_MS: u64 = 2_000;

/// Minimum allowed LS polling interval when configured via `ServerConfig`.
pub const MIN_LS_POLL_INTERVAL_MS: u64 = 200;

/// Activity window (15 seconds) during which an idle/updated Antigravity session or subagent is polled.
pub const LS_RECENT_ACTIVITY_WINDOW_MS: i64 = 15_000;

/// Suppression window after resolving or stopping an LS permission so the poller does not re-emit it.
pub const LS_RECENTLY_RESOLVED_SUPPRESS_MS: u64 = 3_000;

/// Returns `true` when `perm_id` belongs to an external permission source (Hook bridge or Antigravity LS)
/// rather than a local ACP stdio session.
pub fn is_external_permission_id(perm_id: &str) -> bool {
    perm_id.starts_with(HOOK_PERM_ID_PREFIX) || is_ls_permission_id(perm_id)
}

/// Injectable inspection hook for polling waiting LS interactions.
pub type LsInspectFn = Arc<dyn Fn(&str) -> (Option<WaitingInteraction>, bool) + Send + Sync>;

/// Injectable resolution hook for answering targeted waiting LS interactions.
pub type LsResolveFn = Arc<
    dyn Fn(
            &str,
            Option<&LsPermissionTarget>,
            bool,
            Option<&str>,
            Option<&[AskQuestionAnswer]>,
        ) -> Result<(), LsResolveError>
        + Send
        + Sync,
>;

/// Pluggable Language Server inspection/resolution hooks (defaults to loopback `curl` RPCs).
#[derive(Clone)]
pub struct LsPermissionHooks {
    pub inspect: LsInspectFn,
    pub resolve: LsResolveFn,
}

impl Default for LsPermissionHooks {
    fn default() -> Self {
        Self {
            inspect: Arc::new(inspect_waiting_interaction_direct),
            resolve: Arc::new(resolve_targeted_interaction_direct),
        }
    }
}

/// Counters reported by a single [`LsPermissionManager::poll_once`] pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LsPollStats {
    pub polled_targets: usize,
    pub surfaced: usize,
    pub cleared: usize,
    pub auto_approved: usize,
    pub status_transitions: usize,
}

/// Error returned by [`LsPermissionManager::decide_permission_blocking`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LsDecideError {
    NotFound(String),
    Conflict(String),
    UpstreamFailed(String),
}

impl std::fmt::Display for LsDecideError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(msg) | Self::Conflict(msg) | Self::UpstreamFailed(msg) => {
                write!(f, "{msg}")
            }
        }
    }
}

struct PollCandidate {
    session_id: String,
    cascade_id: String,
    project_name: String,
    parent_session_id: Option<String>,
    subagent_name: Option<String>,
}

struct InflightGuard<'a> {
    set: &'a Mutex<HashSet<String>>,
    perm_id: String,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.set.lock() {
            guard.remove(&self.perm_id);
        }
    }
}

/// Coordinates polling, auto-approval, deduplication, suppression, and targeted resolution
/// of Antigravity Language Server permission interactions.
pub struct LsPermissionManager {
    hooks: RwLock<LsPermissionHooks>,
    inflight_decisions: Mutex<HashSet<String>>,
    recently_resolved: Mutex<HashMap<String, Instant>>,
    seen_statuses: Mutex<Option<HashMap<String, SessionStatus>>>,
}

impl Default for LsPermissionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LsPermissionManager {
    /// Creates a manager wired to live loopback Antigravity Language Server RPCs.
    pub fn new() -> Self {
        Self {
            hooks: RwLock::new(LsPermissionHooks::default()),
            inflight_decisions: Mutex::new(HashSet::new()),
            recently_resolved: Mutex::new(HashMap::new()),
            seen_statuses: Mutex::new(None),
        }
    }

    /// Replaces the inspection and resolution hooks (intended for deterministic tests).
    pub fn set_hooks(&self, hooks: LsPermissionHooks) {
        let mut guard = self
            .hooks
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = hooks;
    }

    fn current_hooks(&self) -> LsPermissionHooks {
        self.hooks
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn is_recently_resolved(&self, perm_id: &str) -> bool {
        let ttl = Duration::from_millis(LS_RECENTLY_RESOLVED_SUPPRESS_MS);
        let mut map = self
            .recently_resolved
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.retain(|_, ts| ts.elapsed() < ttl);
        map.contains_key(perm_id)
    }

    fn mark_resolved(&self, perm_id: &str) {
        let mut map = self
            .recently_resolved
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.insert(perm_id.to_string(), Instant::now());
    }

    /// Marks the given permission IDs as recently resolved so the poller suppresses them briefly.
    pub fn mark_session_permissions_resolved(&self, perm_ids: &[String]) {
        if perm_ids.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut map = self
            .recently_resolved
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for id in perm_ids {
            map.insert(id.clone(), now);
        }
    }

    fn is_inflight(&self, perm_id: &str) -> bool {
        self.inflight_decisions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(perm_id)
    }

    /// Removes and broadcasts resolution for any pending LS permissions belonging to `session_id`,
    /// suppresses them briefly, and invalidates waiting caches.
    pub fn clear_session_ls_permissions(
        &self,
        live: &RwLock<ServerLiveState>,
        ws_tx: &broadcast::Sender<WsServerMessage>,
        ui_event_tx: &std::sync::Mutex<Vec<std::sync::mpsc::Sender<ServerUiEvent>>>,
        session_id: &str,
    ) -> usize {
        let sid = session_id.trim();
        if sid.is_empty() {
            return 0;
        }
        let removed: Vec<PendingPermissionInfo> = {
            let mut guard = live
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ids: Vec<String> = guard
                .pending_permissions
                .iter()
                .filter(|(id, perm)| is_ls_permission_id(id) && perm.belongs_to_session(sid))
                .map(|(id, _)| id.clone())
                .collect();
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(info) = guard.pending_permissions.remove(&id) {
                    out.push(info);
                }
            }
            out
        };

        if removed.is_empty() {
            invalidate_waiting_cache(sid);
            return 0;
        }

        let ids: Vec<String> = removed.iter().map(|p| p.id.clone()).collect();
        self.mark_session_permissions_resolved(&ids);
        invalidate_waiting_cache(sid);
        let mut had_subagent = false;
        for info in &removed {
            if info.parent_session_id.is_some() {
                had_subagent = true;
            }
            invalidate_waiting_cache(&info.session_id);
            emit_permission_resolved(ws_tx, ui_event_tx, &info.id, &info.session_id);
        }
        if had_subagent {
            emit_metadata_resync_parts(ws_tx, ui_event_tx);
        }
        removed.len()
    }

    /// Executes one polling pass across active/recent Antigravity sessions, peers, and subagents.
    #[allow(clippy::too_many_arguments)]
    pub fn poll_once(
        &self,
        paths: &WorkspacePaths,
        settings_store: Option<&SettingsStore>,
        live: &RwLock<ServerLiveState>,
        hook_bridge: &HookBridge,
        auto_approve: &AutoApproveManager,
        ws_tx: &broadcast::Sender<WsServerMessage>,
        ui_event_tx: &std::sync::Mutex<Vec<std::sync::mpsc::Sender<ServerUiEvent>>>,
        notifications: Option<&ServerNotificationHub>,
        now_ms: i64,
    ) -> LsPollStats {
        let mut stats = LsPollStats::default();
        let Ok((meta, _)) = load_merged_snapshot_blocking(paths, settings_store, live, now_ms)
        else {
            return stats;
        };
        let state_metas = settings_store
            .map(load_all_session_agent_meta)
            .unwrap_or_default();

        let (stopped_ids, existing_ls_by_session, non_ls_sessions, recent_acp_ids) = {
            let mut guard = live
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let stopped: HashSet<String> =
                guard.active_stopped_subagents(now_ms).into_keys().collect();
            let recent_acp: HashSet<String> = guard
                .recent_acp_completions
                .iter()
                .filter(|(_, ts)| {
                    now_ms.saturating_sub(**ts) < crate::live::RECENT_ACP_COMPLETION_TTL_MS
                })
                .map(|(sid, _)| sid.clone())
                .collect();
            let mut ls_map: HashMap<String, Vec<String>> = HashMap::new();
            let mut non_ls: HashSet<String> = HashSet::new();
            for (id, perm) in &guard.pending_permissions {
                if is_ls_permission_id(id) {
                    ls_map
                        .entry(perm.session_id.clone())
                        .or_default()
                        .push(id.clone());
                } else {
                    non_ls.insert(perm.session_id.clone());
                }
            }
            (stopped, ls_map, non_ls, recent_acp)
        };

        // Detect external session status transitions (e.g. Antigravity IDE Running -> Idle/Error)
        // so connected PWAs resync live and notifications flow through ServerNotificationHub.
        let mut status_notifications: Vec<NewNotificationInput> = Vec::new();
        let mut completed_sids: Vec<String> = Vec::new();
        let mut restarted_sids: Vec<String> = Vec::new();
        {
            let mut seen_guard = self
                .seen_statuses
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut next_statuses = HashMap::with_capacity(meta.snapshot.sessions.len());
            for sess in &meta.snapshot.sessions {
                next_statuses.insert(sess.id.clone(), sess.status);
            }
            if let Some(prev_statuses) = seen_guard.as_ref() {
                for sess in &meta.snapshot.sessions {
                    let Some(&prev) = prev_statuses.get(&sess.id) else {
                        continue;
                    };
                    if prev == sess.status {
                        continue;
                    }
                    stats.status_transitions = stats.status_transitions.saturating_add(1);
                    let was_active = matches!(
                        prev,
                        SessionStatus::Running | SessionStatus::WaitingPermission
                    );
                    let is_active = matches!(
                        sess.status,
                        SessionStatus::Running | SessionStatus::WaitingPermission
                    );
                    if was_active && sess.status == SessionStatus::Idle {
                        let suppressed =
                            stopped_ids.contains(&sess.id) || recent_acp_ids.contains(&sess.id);
                        if !suppressed {
                            completed_sids.push(sess.id.clone());
                            let summary =
                                (!sess.summary.trim().is_empty()).then_some(sess.summary.as_str());
                            status_notifications.push(build_session_notification_input(
                                NotificationKind::SessionDone,
                                &sess.id,
                                Some(&sess.project_name),
                                Some(&sess.title),
                                summary,
                                now_ms,
                            ));
                        }
                    } else if was_active && sess.status == SessionStatus::Error {
                        if !recent_acp_ids.contains(&sess.id) {
                            let summary =
                                (!sess.summary.trim().is_empty()).then_some(sess.summary.as_str());
                            status_notifications.push(build_session_notification_input(
                                NotificationKind::SessionError,
                                &sess.id,
                                Some(&sess.project_name),
                                Some(&sess.title),
                                summary,
                                now_ms,
                            ));
                        }
                    } else if !was_active && is_active {
                        restarted_sids.push(sess.id.clone());
                    }
                }
            }
            *seen_guard = Some(next_statuses);
        }

        if let Some(store) = settings_store {
            for sid in &completed_sids {
                if let Err(err) = agent_desk_core::metadata::set_session_completed_at(
                    store,
                    sid,
                    Some(now_ms),
                    now_ms,
                ) {
                    eprintln!(
                        "[agent-desk-server] warning: failed to persist session_completed_at for {sid}: {err}"
                    );
                }
            }
            for sid in &restarted_sids {
                if let Err(err) =
                    agent_desk_core::metadata::set_session_completed_at(store, sid, None, now_ms)
                {
                    eprintln!(
                        "[agent-desk-server] warning: failed to clear session_completed_at for {sid}: {err}"
                    );
                }
            }
        }
        if let Some(hub) = notifications {
            for input in status_notifications {
                hub.publish(input, now_ms);
            }
        }
        if stats.status_transitions > 0 {
            emit_metadata_resync_parts(ws_tx, ui_event_tx);
        }

        let mut candidates = Vec::new();
        for sess in &meta.snapshot.sessions {
            if sess.agent_type != AgentType::Antigravity {
                continue;
            }
            let cascade_id = state_metas
                .get(&sess.id)
                .and_then(|m| m.peer_sessions.get(AgentType::Antigravity.as_str()))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    if !sess.is_multi_agent {
                        return None;
                    }
                    load_effective_session_agent_meta(settings_store, &paths.hub_db, &sess.id)
                        .ok()
                        .flatten()
                        .and_then(|meta| {
                            meta.peer_sessions
                                .get(AgentType::Antigravity.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                        })
                })
                .unwrap_or_else(|| sess.id.clone());

            let parent_stopped =
                stopped_ids.contains(&sess.id) || stopped_ids.contains(&cascade_id);
            let parent_has_ls = existing_ls_by_session.contains_key(&sess.id);
            let parent_recent = sess.updated_at_ms > 0
                && now_ms.saturating_sub(sess.updated_at_ms) < LS_RECENT_ACTIVITY_WINDOW_MS;
            let parent_eligible = !parent_stopped
                && !cascade_id.starts_with("agy-")
                && !non_ls_sessions.contains(&sess.id)
                && !hook_bridge.has_pending_for_session(&sess.id)
                && (matches!(
                    sess.status,
                    SessionStatus::Running | SessionStatus::WaitingPermission
                ) || sess.waiting_subagents
                    || parent_has_ls
                    || parent_recent);

            if parent_eligible {
                candidates.push(PollCandidate {
                    session_id: sess.id.clone(),
                    cascade_id,
                    project_name: sess.project_name.clone(),
                    parent_session_id: None,
                    subagent_name: None,
                });
            }

            if !parent_stopped {
                for sub in &sess.subagents {
                    let sub_stopped = stopped_ids.contains(&sub.id);
                    let sub_has_ls = existing_ls_by_session.contains_key(&sub.id);
                    let sub_recent = sub.updated_at_ms > 0
                        && now_ms.saturating_sub(sub.updated_at_ms) < LS_RECENT_ACTIVITY_WINDOW_MS;
                    let sub_eligible = !sub_stopped
                        && !sub.id.starts_with("agy-")
                        && !non_ls_sessions.contains(&sub.id)
                        && !hook_bridge.has_pending_for_session(&sub.id)
                        && (matches!(
                            sub.status,
                            SessionStatus::Running | SessionStatus::WaitingPermission
                        ) || sub_has_ls
                            || sub_recent);
                    if sub_eligible {
                        candidates.push(PollCandidate {
                            session_id: sub.id.clone(),
                            cascade_id: sub.id.clone(),
                            project_name: sess.project_name.clone(),
                            parent_session_id: Some(sess.id.clone()),
                            subagent_name: Some(sub.name.clone()),
                        });
                    }
                }
            }
        }

        let hooks = self.current_hooks();
        let aa_cfg = auto_approve.effective_config();

        for cand in candidates {
            stats.polled_targets = stats.polled_targets.saturating_add(1);
            let (waiting_opt, reachable) = (hooks.inspect)(&cand.cascade_id);
            if !reachable {
                // Keep existing LS cards intact on transient LS unreachability.
                continue;
            }

            let Some(waiting) = waiting_opt else {
                let cleared_any =
                    self.clear_matching_ls_except(live, ws_tx, ui_event_tx, &cand.session_id, None);
                stats.cleared = stats.cleared.saturating_add(cleared_any);
                continue;
            };

            let perm_id = format_ls_permission_id(&cand.session_id, &waiting);
            if self.is_inflight(&perm_id) || self.is_recently_resolved(&perm_id) {
                continue;
            }

            // Drop any stale LS card for an older step/stage on the same target.
            let stale_cleared = self.clear_matching_ls_except(
                live,
                ws_tx,
                ui_event_tx,
                &cand.session_id,
                Some(&perm_id),
            );
            stats.cleared = stats.cleared.saturating_add(stale_cleared);

            let verdict = evaluate_auto_approve_with_parent(
                &aa_cfg,
                &cand.session_id,
                cand.parent_session_id.as_deref(),
                Some(cand.project_name.as_str()),
                &waiting.tool_name,
                &waiting.questions,
            );
            match verdict {
                AutoApproveVerdict::ApproveTool => {
                    let target = parse_ls_permission_id(&perm_id);
                    if matches!(
                        (hooks.resolve)(&cand.cascade_id, target.as_ref(), true, None, None),
                        Ok(()) | Err(LsResolveError::NoWaitingInteraction)
                    ) {
                        self.mark_resolved(&perm_id);
                        invalidate_waiting_cache(&cand.cascade_id);
                        stats.auto_approved = stats.auto_approved.saturating_add(1);
                        continue;
                    }
                }
                AutoApproveVerdict::ApproveAskQuestions(answers) => {
                    let target = parse_ls_permission_id(&perm_id);
                    if matches!(
                        (hooks.resolve)(
                            &cand.cascade_id,
                            target.as_ref(),
                            true,
                            None,
                            Some(&answers),
                        ),
                        Ok(()) | Err(LsResolveError::NoWaitingInteraction)
                    ) {
                        self.mark_resolved(&perm_id);
                        invalidate_waiting_cache(&cand.cascade_id);
                        stats.auto_approved = stats.auto_approved.saturating_add(1);
                        continue;
                    }
                }
                AutoApproveVerdict::Manual => {}
            }

            let info = waiting.to_pending_permission(
                &cand.session_id,
                cand.parent_session_id.clone(),
                cand.subagent_name.clone(),
                now_ms,
            );
            let inserted = {
                let mut guard = live
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if guard.pending_permissions.contains_key(&perm_id) {
                    false
                } else {
                    guard
                        .pending_permissions
                        .insert(perm_id.clone(), info.clone());
                    true
                }
            };
            if inserted {
                stats.surfaced = stats.surfaced.saturating_add(1);
                let _ = ws_tx.send(WsServerMessage::AcpEvent {
                    event: AcpEvent::PermissionRequested(info.clone()),
                });
                emit_ui_event_to(
                    ui_event_tx,
                    ServerUiEvent::HookPermissionRequested(info.clone()),
                );
                if info.parent_session_id.is_some() {
                    emit_metadata_resync_parts(ws_tx, ui_event_tx);
                }
                if let Some(hub) = notifications {
                    hub.publish(
                        build_permission_notification_input(
                            &info,
                            Some(&cand.project_name),
                            now_ms,
                        ),
                        now_ms,
                    );
                }
            }
        }

        stats
    }

    fn clear_matching_ls_except(
        &self,
        live: &RwLock<ServerLiveState>,
        ws_tx: &broadcast::Sender<WsServerMessage>,
        ui_event_tx: &std::sync::Mutex<Vec<std::sync::mpsc::Sender<ServerUiEvent>>>,
        session_id: &str,
        keep_id: Option<&str>,
    ) -> usize {
        let removed: Vec<PendingPermissionInfo> = {
            let mut guard = live
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ids: Vec<String> = guard
                .pending_permissions
                .iter()
                .filter(|(id, perm)| {
                    is_ls_permission_id(id)
                        && perm.session_id == session_id
                        && keep_id != Some(id.as_str())
                        && !self.is_inflight(id)
                })
                .map(|(id, _)| id.clone())
                .collect();
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(info) = guard.pending_permissions.remove(&id) {
                    out.push(info);
                }
            }
            out
        };

        let mut had_subagent = false;
        for info in &removed {
            if info.parent_session_id.is_some() {
                had_subagent = true;
            }
            emit_permission_resolved(ws_tx, ui_event_tx, &info.id, &info.session_id);
        }
        if had_subagent {
            emit_metadata_resync_parts(ws_tx, ui_event_tx);
        }
        removed.len()
    }

    /// Resolves a pending LS permission card with double-tap protection and stale-target verification.
    #[allow(clippy::too_many_arguments)]
    pub fn decide_permission_blocking(
        &self,
        perm_id: &str,
        allow: bool,
        reason: Option<String>,
        answers: Option<Vec<AskQuestionAnswer>>,
        paths: &WorkspacePaths,
        settings_store: Option<&SettingsStore>,
        live: &RwLock<ServerLiveState>,
        ws_tx: &broadcast::Sender<WsServerMessage>,
        ui_event_tx: &std::sync::Mutex<Vec<std::sync::mpsc::Sender<ServerUiEvent>>>,
    ) -> Result<bool, LsDecideError> {
        if !is_ls_permission_id(perm_id) {
            return Ok(false);
        }

        let info = {
            let guard = live.read().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .pending_permissions
                .get(perm_id)
                .cloned()
                .ok_or_else(|| {
                    LsDecideError::NotFound(format!("permission '{perm_id}' not found"))
                })?
        };

        {
            let mut inflight = self
                .inflight_decisions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !inflight.insert(perm_id.to_string()) {
                return Err(LsDecideError::Conflict(
                    "permission decision already in progress".to_string(),
                ));
            }
        }
        let _guard = InflightGuard {
            set: &self.inflight_decisions,
            perm_id: perm_id.to_string(),
        };

        let cascade_id =
            load_effective_session_agent_meta(settings_store, &paths.hub_db, &info.session_id)
                .ok()
                .flatten()
                .and_then(|meta| {
                    meta.peer_sessions
                        .get(AgentType::Antigravity.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_else(|| info.session_id.clone());

        let selected_opt = filter_default_reason(reason.as_deref());
        let target = parse_ls_permission_id(perm_id);
        invalidate_waiting_cache(&cascade_id);

        let hooks = self.current_hooks();
        let res = (hooks.resolve)(
            &cascade_id,
            target.as_ref(),
            allow,
            selected_opt,
            answers.as_deref(),
        );
        invalidate_waiting_cache(&cascade_id);

        match res {
            Ok(()) | Err(LsResolveError::NoWaitingInteraction) => {
                self.mark_resolved(perm_id);
                let removed_subagent = {
                    let mut guard = live
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard
                        .pending_permissions
                        .remove(perm_id)
                        .is_some_and(|p| p.parent_session_id.is_some())
                };
                emit_permission_resolved(ws_tx, ui_event_tx, perm_id, &info.session_id);
                if removed_subagent || info.parent_session_id.is_some() {
                    emit_metadata_resync_parts(ws_tx, ui_event_tx);
                }
                Ok(true)
            }
            Err(err) => Err(LsDecideError::UpstreamFailed(err.to_string())),
        }
    }

    /// Sweeps currently pending LS permissions when Auto-Approve is turned on.
    #[allow(clippy::too_many_arguments)]
    pub fn sweep_auto_approve_pending(
        &self,
        cfg: &AutoApproveConfig,
        session_projects: &HashMap<String, String>,
        paths: &WorkspacePaths,
        settings_store: Option<&SettingsStore>,
        live: &RwLock<ServerLiveState>,
        ws_tx: &broadcast::Sender<WsServerMessage>,
        ui_event_tx: &std::sync::Mutex<Vec<std::sync::mpsc::Sender<ServerUiEvent>>>,
    ) -> usize {
        let candidates: Vec<PendingPermissionInfo> = {
            let guard = live.read().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .pending_permissions
                .iter()
                .filter(|(id, _)| is_ls_permission_id(id))
                .map(|(_, perm)| perm.clone())
                .collect()
        };

        let mut resolved_count = 0usize;
        for perm in candidates {
            let project_name = session_projects
                .get(&perm.session_id)
                .or_else(|| {
                    perm.parent_session_id
                        .as_deref()
                        .and_then(|pid| session_projects.get(pid))
                })
                .map(String::as_str);
            let verdict = evaluate_auto_approve_with_parent(
                cfg,
                &perm.session_id,
                perm.parent_session_id.as_deref(),
                project_name,
                &perm.tool_name,
                &perm.questions,
            );
            let (should_resolve, answers) = match verdict {
                AutoApproveVerdict::ApproveTool => (true, None),
                AutoApproveVerdict::ApproveAskQuestions(ans) => (true, Some(ans)),
                AutoApproveVerdict::Manual => (false, None),
            };
            if should_resolve
                && matches!(
                    self.decide_permission_blocking(
                        &perm.id,
                        true,
                        Some("Auto-approved".to_string()),
                        answers,
                        paths,
                        settings_store,
                        live,
                        ws_tx,
                        ui_event_tx,
                    ),
                    Ok(true)
                )
            {
                resolved_count = resolved_count.saturating_add(1);
            }
        }
        resolved_count
    }
}

fn evaluate_auto_approve_with_parent(
    cfg: &AutoApproveConfig,
    session_id: &str,
    parent_session_id: Option<&str>,
    project_name: Option<&str>,
    tool_name: &str,
    questions: &[agent_desk_core::questions::AskQuestionItem],
) -> AutoApproveVerdict {
    let direct = evaluate_auto_approve(cfg, session_id, project_name, tool_name, questions);
    if !matches!(direct, AutoApproveVerdict::Manual) {
        return direct;
    }
    if let Some(parent_id) = parent_session_id.map(str::trim).filter(|s| !s.is_empty()) {
        return evaluate_auto_approve(cfg, parent_id, project_name, tool_name, questions);
    }
    AutoApproveVerdict::Manual
}

fn filter_default_reason(raw: Option<&str>) -> Option<&str> {
    let trimmed = raw?.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed,
            "Approved from mobile"
                | "Denied from mobile"
                | "Auto-approved"
                | "Auto-approved (recommended)"
        )
    {
        None
    } else {
        Some(trimmed)
    }
}

fn emit_permission_resolved(
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &std::sync::Mutex<Vec<std::sync::mpsc::Sender<ServerUiEvent>>>,
    perm_id: &str,
    session_id: &str,
) {
    let _ = ws_tx.send(WsServerMessage::AcpEvent {
        event: AcpEvent::PermissionResolved {
            perm_id: perm_id.to_string(),
            session_id: session_id.to_string(),
        },
    });
    emit_ui_event_to(
        ui_event_tx,
        ServerUiEvent::HookPermissionResolved {
            perm_id: perm_id.to_string(),
            session_id: session_id.to_string(),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_external_permission_id_matches_hooks_and_ls_ids_only() {
        assert!(is_external_permission_id("hook-perm-12"));
        assert!(is_external_permission_id(
            "perm-conv1-ls-a1b2c3d4-4-runCommand"
        ));
        assert!(!is_external_permission_id("acp-perm-1"));
        assert!(!is_external_permission_id("perm-bad-ls-short-1-run"));
    }

    #[test]
    fn filter_default_reason_strips_boilerplate_and_keeps_custom() {
        assert_eq!(filter_default_reason(None), None);
        assert_eq!(filter_default_reason(Some("  ")), None);
        assert_eq!(filter_default_reason(Some("Approved from mobile")), None);
        assert_eq!(filter_default_reason(Some("Denied from mobile")), None);
        assert_eq!(filter_default_reason(Some("Auto-approved")), None);
        assert_eq!(
            filter_default_reason(Some("Auto-approved (recommended)")),
            None
        );
        assert_eq!(
            filter_default_reason(Some(" use pnpm instead ")),
            Some("use pnpm instead")
        );
    }

    #[test]
    fn poll_once_detects_session_completion_and_error_transitions_without_startup_spam() {
        use agent_desk_core::notifications::{
            NotificationListFilter, NotificationPreferencesPatch,
        };
        use std::sync::atomic::{AtomicU64, Ordering};

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-ls-poller-transitions-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let paths = WorkspacePaths::from_home(&temp_dir);
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        let store = Arc::new(SettingsStore::open(temp_dir.join("state.db")).unwrap());
        let live = RwLock::new(ServerLiveState::default());
        let hooks = HookBridge::new(false);
        let auto_approve = AutoApproveManager::new(AutoApproveConfig::default());
        let (ws_tx, mut ws_rx) = broadcast::channel(32);
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let ui_event_tx = Arc::new(Mutex::new(vec![ui_tx]));
        let (push_tx, mut push_rx) = tokio::sync::mpsc::unbounded_channel();
        let notifications = ServerNotificationHub::new(
            Some(Arc::clone(&store)),
            ws_tx.clone(),
            Arc::clone(&ui_event_tx),
            Some(push_tx),
        );

        let mgr = LsPermissionManager::new();
        mgr.set_hooks(LsPermissionHooks {
            inspect: Arc::new(|_| (None, true)),
            resolve: Arc::new(|_, _, _, _, _| Ok(())),
        });

        let put_hub_session = |sid: &str, status: &str, summary: &str, updated_at: &str| {
            let payload = serde_json::json!({
                "id": sid,
                "nodeId": "local",
                "agentType": "antigravity",
                "workspacePath": "/tmp/demo",
                "projectName": "DemoProj",
                "title": "Build feature",
                "status": status,
                "summary": summary,
                "updatedAt": updated_at,
            });
            hub_store
                .set_kv("session", sid, &payload.to_string())
                .unwrap();
        };

        // 1. Seed initial hub.db state with four Running sessions (one stopped subagent/session).
        put_hub_session("s-run", "running", "Working...", "2026-12-23T10:00:00Z");
        put_hub_session("s-acp", "running", "Managed turn", "2026-12-23T10:00:00Z");
        put_hub_session("s-stop", "running", "Stopping", "2026-12-23T10:00:00Z");
        put_hub_session("s-err", "running", "Deploying", "2026-12-23T10:00:00Z");

        let stats1 = mgr.poll_once(
            &paths,
            Some(&store),
            &live,
            &hooks,
            &auto_approve,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            10_000,
        );
        assert_eq!(stats1.status_transitions, 0);
        assert!(push_rx.try_recv().is_err(), "first poll must not emit push");
        assert!(ws_rx.try_recv().is_err(), "first poll must not emit resync");
        assert_eq!(notifications.unread_count().unwrap(), 0);

        // 2. Transition s-run -> Idle, s-acp -> Idle (recent ACP), s-stop -> Idle (stopped), s-err -> Error.
        put_hub_session("s-run", "idle", "All tests green", "2026-12-23T10:00:02Z");
        put_hub_session("s-acp", "idle", "Managed turn", "2026-12-23T10:00:02Z");
        put_hub_session("s-stop", "idle", "Stopped", "2026-12-23T10:00:02Z");
        put_hub_session("s-err", "error", "Build failed", "2026-12-23T10:00:02Z");
        {
            let mut g = live.write().unwrap();
            g.record_recent_acp_completion("s-acp", 11_500);
            g.record_subagent_stopped("s-stop", 11_500);
        }

        let stats2 = mgr.poll_once(
            &paths,
            Some(&store),
            &live,
            &hooks,
            &auto_approve,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            12_000,
        );
        assert_eq!(stats2.status_transitions, 4);

        let rows = notifications
            .list(&NotificationListFilter::default())
            .unwrap();
        assert_eq!(
            rows.len(),
            2,
            "expected done for s-run and error for s-err, skipping s-acp and s-stop"
        );
        let mut pushes = Vec::new();
        while let Ok(p) = push_rx.try_recv() {
            pushes.push(p);
        }
        assert_eq!(
            pushes.len(),
            2,
            "expected done push for s-run and error push for s-err, skipping s-acp and s-stop"
        );
        let done_push = pushes
            .iter()
            .find(|p| p.session_id == "s-run")
            .expect("missing done push for s-run");
        assert_eq!(done_push.kind, "done");
        assert_eq!(done_push.tag, "session-done:s-run");
        assert_eq!(done_push.title, "Agent completed • DemoProj");
        assert_eq!(done_push.body, "Build feature — All tests green");

        let err_push = pushes
            .iter()
            .find(|p| p.session_id == "s-err")
            .expect("missing error push for s-err");
        assert_eq!(err_push.kind, "error");
        assert_eq!(err_push.tag, "session-err:s-err");
        assert_eq!(err_push.title, "Agent error • DemoProj");

        let mut saw_resync = false;
        let mut notif_ws = 0usize;
        while let Ok(msg) = ws_rx.try_recv() {
            match msg {
                WsServerMessage::Resync => saw_resync = true,
                WsServerMessage::NotificationCreated { .. } => notif_ws += 1,
                _ => {}
            }
        }
        assert!(saw_resync, "status transition must broadcast WS Resync");
        assert_eq!(notif_ws, 2);
        let mut notif_ui = 0usize;
        while let Ok(ev) = ui_rx.try_recv() {
            if matches!(ev, ServerUiEvent::NotificationCreated { .. }) {
                notif_ui += 1;
            }
        }
        assert_eq!(notif_ui, 2);

        let (overrides, _) = agent_desk_core::metadata::read_state_overrides(&store).unwrap();
        assert_eq!(
            overrides
                .session_completed_at
                .get("s-run")
                .and_then(|e| e.completed_at_ms),
            Some(12_000)
        );

        // 3. Re-running s-run clears session_completed_at and emits Resync without push.
        put_hub_session("s-run", "running", "Working again", "2026-12-23T10:00:05Z");
        let stats3 = mgr.poll_once(
            &paths,
            Some(&store),
            &live,
            &hooks,
            &auto_approve,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            15_000,
        );
        assert_eq!(stats3.status_transitions, 1);
        assert!(push_rx.try_recv().is_err());
        assert!(matches!(ws_rx.try_recv(), Ok(WsServerMessage::Resync)));
        let (overrides2, _) = agent_desk_core::metadata::read_state_overrides(&store).unwrap();
        assert_eq!(
            overrides2
                .session_completed_at
                .get("s-run")
                .and_then(|e| e.completed_at_ms),
            None
        );

        // 4. Disabling session_done suppresses DB/WS/UI/Push on external completion.
        notifications
            .update_preferences(&NotificationPreferencesPatch {
                session_done: Some(false),
                ..Default::default()
            })
            .unwrap();
        while ws_rx.try_recv().is_ok() {}
        while ui_rx.try_recv().is_ok() {}

        put_hub_session("s-run", "idle", "Done while muted", "2026-12-23T10:00:10Z");
        let stats4 = mgr.poll_once(
            &paths,
            Some(&store),
            &live,
            &hooks,
            &auto_approve,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            20_000,
        );
        assert_eq!(stats4.status_transitions, 1);
        assert_eq!(notifications.unread_count().unwrap(), 2);
        assert!(push_rx.try_recv().is_err());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn poll_once_routes_ls_permission_through_hub_dedupes_and_gates_preference() {
        use agent_desk_core::notifications::{
            NotificationListFilter, NotificationPreferencesPatch,
        };
        use std::sync::atomic::{AtomicU64, Ordering};

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-ls-poller-perm-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let paths = WorkspacePaths::from_home(&temp_dir);
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        let store = Arc::new(SettingsStore::open(temp_dir.join("state.db")).unwrap());
        let live = RwLock::new(ServerLiveState::default());
        let hooks = HookBridge::new(false);
        let auto_approve = AutoApproveManager::new(AutoApproveConfig::default());
        let (ws_tx, mut ws_rx) = broadcast::channel(32);
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let ui_event_tx = Arc::new(Mutex::new(vec![ui_tx]));
        let (push_tx, mut push_rx) = tokio::sync::mpsc::unbounded_channel();
        let notifications = ServerNotificationHub::new(
            Some(Arc::clone(&store)),
            ws_tx.clone(),
            Arc::clone(&ui_event_tx),
            Some(push_tx),
        );

        let waiting = WaitingInteraction {
            trajectory_id: "traj-ls-1".to_string(),
            step_index: 3,
            interaction_kind: "runCommand".to_string(),
            tool_name: "run_command".to_string(),
            summary: "cargo test".to_string(),
            options: Vec::new(),
            questions: Vec::new(),
            args_json: "{}".to_string(),
        };
        let waiting_slot = Arc::new(Mutex::new(Some(waiting.clone())));
        let waiting_ref = Arc::clone(&waiting_slot);

        let mgr = LsPermissionManager::new();
        mgr.set_hooks(LsPermissionHooks {
            inspect: Arc::new(move |_| (waiting_ref.lock().unwrap().clone(), true)),
            resolve: Arc::new(|_, _, _, _, _| Ok(())),
        });

        hub_store
            .set_kv(
                "session",
                "conv-ls-notif",
                &serde_json::json!({
                    "id": "conv-ls-notif",
                    "nodeId": "local",
                    "agentType": "antigravity",
                    "workspacePath": "/tmp/demo",
                    "projectName": "DemoProj",
                    "title": "Fix bug",
                    "status": "running",
                    "summary": "Running tests",
                    "updatedAt": "2026-12-23T10:00:00Z",
                })
                .to_string(),
            )
            .unwrap();

        let expected_perm_id = format_ls_permission_id("conv-ls-notif", &waiting);
        let expected_dedupe = format!("perm:{expected_perm_id}");

        let stats1 = mgr.poll_once(
            &paths,
            Some(&store),
            &live,
            &hooks,
            &auto_approve,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            10_000,
        );
        assert_eq!(stats1.surfaced, 1);

        let rows = notifications
            .list(&NotificationListFilter::default())
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, NotificationKind::SessionPermission);
        assert_eq!(
            rows[0].dedupe_key.as_deref(),
            Some(expected_dedupe.as_str())
        );
        let push = push_rx.try_recv().expect("expected LS permission push");
        assert_eq!(push.tag, expected_dedupe);
        assert_eq!(push.url, "/#/session/conv-ls-notif");

        // Re-poll with same interaction produces zero duplicates.
        let stats2 = mgr.poll_once(
            &paths,
            Some(&store),
            &live,
            &hooks,
            &auto_approve,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            12_000,
        );
        assert_eq!(stats2.surfaced, 0);
        assert_eq!(notifications.unread_count().unwrap(), 1);
        assert!(push_rx.try_recv().is_err());

        // Disabling session_permission suppresses new LS permission notifications while card still surfaces.
        notifications
            .update_preferences(&NotificationPreferencesPatch {
                session_permission: Some(false),
                ..Default::default()
            })
            .unwrap();
        while ws_rx.try_recv().is_ok() {}
        while ui_rx.try_recv().is_ok() {}

        *waiting_slot.lock().unwrap() = Some(WaitingInteraction {
            step_index: 4,
            ..waiting
        });
        let stats3 = mgr.poll_once(
            &paths,
            Some(&store),
            &live,
            &hooks,
            &auto_approve,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            14_000,
        );
        assert_eq!(stats3.surfaced, 1);
        assert_eq!(notifications.unread_count().unwrap(), 1);
        assert!(push_rx.try_recv().is_err());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
