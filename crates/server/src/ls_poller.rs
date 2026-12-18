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
use agent_desk_core::questions::AskQuestionAnswer;
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::workspace::WorkspacePaths;
use tokio::sync::{broadcast, mpsc as tokio_mpsc};

use crate::hook_bridge::{HOOK_PERM_ID_PREFIX, HookBridge};
use crate::live::{ServerLiveState, WsServerMessage};
use crate::push::PushPayload;
use crate::routes::{
    ServerUiEvent, build_permission_push_payload, emit_metadata_resync_parts, emit_ui_event_to,
    load_merged_snapshot_blocking,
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
        push_tx: Option<&tokio_mpsc::UnboundedSender<PushPayload>>,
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

        let (stopped_ids, existing_ls_by_session, non_ls_sessions): (
            HashSet<String>,
            HashMap<String, Vec<String>>,
            HashSet<String>,
        ) = {
            let mut guard = live
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let stopped: HashSet<String> =
                guard.active_stopped_subagents(now_ms).into_keys().collect();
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
            (stopped, ls_map, non_ls)
        };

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
                if let Some(tx) = push_tx {
                    let _ = tx.send(build_permission_push_payload(&info));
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
}
