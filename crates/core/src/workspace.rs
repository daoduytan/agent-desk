use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::AppInfo;
use crate::acp::PendingPermissionInfo;
use crate::antigravity::{
    AntigravitySummariesBundle, ConversationSummary, DEFAULT_SUBAGENT_SUMMARY_LIMIT,
    MAX_SUBAGENT_LINEAGE_DEPTH, RawSubagentSummary, SubagentHint, clean_session_summary,
    extract_parent_subagent_hints, extract_transcript_preview,
    load_conversation_summaries_and_subagents, load_subagent_summary_by_id,
    parse_subagent_transcript_details, parse_transcript, resolve_root_parent_id,
    resolve_subagent_display_name, resolve_subagent_lineage,
};
use crate::hub_reader::{HubData, load_hub_branch_snapshots, load_hub_messages, read_hub_data};
pub use crate::metadata::{
    StateOverrides, TitleOverride, apply_state_overrides_to_session, is_deleted_in_state_overrides,
    normalize_session_hierarchy_and_groups, read_state_overrides,
};
use crate::metadata::{
    load_state_branch_snapshots, merge_effective_groups, merge_effective_labels,
    resolve_base_title_or_fallback,
};
use crate::models::{
    AgentType, ChatMessage, CoreError, PROJECT_SOURCE_INFERRED, Project, Session, SessionStatus,
    SubagentInfo, WorkspaceSnapshot,
};
use crate::projects::{effective_hidden_projects, merge_effective_projects};
use crate::settings_store::SettingsStore;

/// Maximum number of top-level Antigravity conversation summaries loaded per refresh.
pub const DEFAULT_SUMMARY_LIMIT: usize = 300;

/// Maximum number of idle runtime subagents retained per root session.
pub const MAX_IDLE_SUBAGENTS_PER_SESSION: usize = 10;

/// Optimistic stop guard window (in ms) after stopping a runtime subagent.
pub const SUBAGENT_STOP_GUARD_MS: i64 = 8_000;

/// Workspace snapshot paired with pre-rollup base statuses and waiting-subagent hints.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceSnapshotWithMeta {
    pub snapshot: WorkspaceSnapshot,
    pub base_statuses: HashMap<String, SessionStatus>,
    pub waiting_subagents_hints: HashSet<String>,
}

/// Filesystem locations for the read-only desktop workspace databases and transcripts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePaths {
    pub hub_db: PathBuf,
    pub antigravity_summaries_db: PathBuf,
    pub antigravity_brain_dir: PathBuf,
}

impl WorkspacePaths {
    /// Resolves default workspace paths beneath `home_dir`.
    pub fn from_home(home_dir: &Path) -> Self {
        let antigravity_root = home_dir.join(".gemini").join("antigravity");
        Self {
            hub_db: AppInfo::default().default_data_dir(home_dir).join("hub.db"),
            antigravity_summaries_db: antigravity_root.join("conversation_summaries.db"),
            antigravity_brain_dir: antigravity_root.join("brain"),
        }
    }
}

/// Loads and merges read-only `hub.db` overlays with Antigravity conversation summaries.
pub fn load_workspace_snapshot(
    paths: &WorkspacePaths,
    now_ms: i64,
) -> Result<WorkspaceSnapshot, CoreError> {
    load_workspace_snapshot_with_store(paths, None, now_ms)
}

/// Loads and merges read-only `hub.db` overlays, optional writable `state.db` overrides,
/// and Antigravity conversation summaries.
pub fn load_workspace_snapshot_with_store(
    paths: &WorkspacePaths,
    store: Option<&SettingsStore>,
    now_ms: i64,
) -> Result<WorkspaceSnapshot, CoreError> {
    Ok(load_workspace_snapshot_with_meta(paths, store, now_ms)?.snapshot)
}

/// Loads the merged workspace snapshot along with pre-rollup `base_statuses` and
/// `waiting_subagents_hints` for downstream live overlay reconciliation.
pub fn load_workspace_snapshot_with_meta(
    paths: &WorkspacePaths,
    store: Option<&SettingsStore>,
    now_ms: i64,
) -> Result<WorkspaceSnapshotWithMeta, CoreError> {
    let mut hub_data = read_hub_data(&paths.hub_db)?;
    let mut warnings = std::mem::take(&mut hub_data.warnings);

    let local_overrides = if let Some(store) = store {
        let (overrides, mut store_warnings) = read_state_overrides(store)?;
        warnings.append(&mut store_warnings);
        overrides
    } else {
        StateOverrides::default()
    };
    let state_agent_metas = store
        .map(crate::handoff::load_all_session_agent_meta)
        .unwrap_or_default();
    let state_peer_owners = crate::handoff::collect_peer_owners_from_map(&state_agent_metas);

    let labels = merge_effective_labels(std::mem::take(&mut hub_data.labels), &local_overrides);
    let valid_label_ids: HashSet<String> = labels.iter().map(|l| l.id.clone()).collect();

    let (bundle, summaries_available) =
        load_summaries_bundle_with_fallback(&paths.antigravity_summaries_db, now_ms, &mut warnings);
    let mut summary_meta_by_id: HashMap<String, (bool, bool)> =
        HashMap::with_capacity(bundle.top_level.len());
    let mut top_level_ids: HashSet<String> = HashSet::with_capacity(bundle.top_level.len());
    for summary in &bundle.top_level {
        top_level_ids.insert(summary.conversation_id.clone());
        summary_meta_by_id.insert(
            summary.conversation_id.clone(),
            (summary.raw_status_running, summary.waiting_subagents_hint),
        );
    }

    let mut merged = merge_sessions(
        &hub_data,
        &local_overrides.deleted_sessions,
        &state_peer_owners,
        bundle.top_level,
        summaries_available,
    );
    // Append app-managed agent sessions (Cline, Cursor, Devin, OpenCode, Codex) stored in `state.db`
    // without overriding hub/Antigravity sessions that share an id, and honoring tombstones and peer ownership.
    if let Some(store) = store {
        let mut loaded_agent_sessions = Vec::new();
        let mut missing_summary_ids = HashSet::new();
        for mut sess in crate::agent_store::load_agent_sessions(store) {
            let id = sess.id.trim().to_string();
            if id.is_empty()
                || local_overrides.deleted_sessions.contains(&id)
                || hub_data.peer_owner.contains_key(&id)
                || state_peer_owners.contains_key(&id)
            {
                continue;
            }
            if merged.contains_key(&id) {
                continue;
            }
            if sess.agent_type == AgentType::Antigravity
                && let Some(derived) = crate::agent_store::agent_type_from_session_id(&id)
            {
                sess.agent_type = derived;
            }
            if sess.summary.trim().is_empty() {
                missing_summary_ids.insert(id.clone());
            }
            loaded_agent_sessions.push((id, sess));
        }
        let backfilled =
            crate::agent_store::load_latest_agent_summaries(store, &missing_summary_ids);
        for (id, mut sess) in loaded_agent_sessions {
            if sess.summary.trim().is_empty()
                && let Some(summary) = backfilled.get(&id)
            {
                sess.summary = summary.clone();
            }
            merged.insert(id, sess);
        }
    }
    for sess in merged.values_mut() {
        let base_title = sess.title.clone();
        apply_session_overlays(sess, &hub_data);
        apply_state_overrides_to_session(sess, &base_title, &local_overrides, &valid_label_ids);
        if let Some(meta) = state_agent_metas.get(&sess.id) {
            apply_state_agent_meta_overlay(sess, meta);
        }
    }
    if let Some(store) = store {
        let missing_multi_ids: HashSet<String> = merged
            .values()
            .filter(|sess| sess.is_multi_agent && sess.summary.trim().is_empty())
            .map(|sess| sess.id.clone())
            .collect();
        if !missing_multi_ids.is_empty() {
            let multi_summaries =
                crate::handoff::load_latest_multi_agent_summaries(store, &missing_multi_ids);
            for (id, summary) in multi_summaries {
                if let Some(sess) = merged.get_mut(&id)
                    && sess.summary.trim().is_empty()
                {
                    sess.summary = summary;
                }
            }
        }
    }

    let effective_hidden = effective_hidden_projects(&hub_data.hidden_projects, &local_overrides);
    let effective_projects =
        merge_effective_projects(std::mem::take(&mut hub_data.projects), &local_overrides);

    let visible: Vec<Session> = merged
        .into_values()
        .filter(|sess| {
            !is_project_hidden(&effective_hidden, &sess.project_name, &sess.workspace_path)
        })
        .collect();

    let mut sessions = dedupe_agy_placeholders(visible);
    sessions.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut base_statuses = HashMap::with_capacity(sessions.len());
    let mut waiting_subagents_hints = HashSet::new();
    for sess in &sessions {
        let completed_after_update = sess
            .last_completed_at_ms
            .is_some_and(|c| c > 0 && c >= sess.updated_at_ms);
        let summary_meta = if sess.agent_type == AgentType::Antigravity
            && !sess.is_multi_agent
            && summaries_available
        {
            summary_meta_by_id.get(&sess.id).copied()
        } else {
            None
        };
        let base_status = match summary_meta {
            Some((raw_running, _)) => {
                if raw_running && !completed_after_update {
                    SessionStatus::Running
                } else if sess.status == SessionStatus::Error {
                    SessionStatus::Error
                } else {
                    SessionStatus::Idle
                }
            }
            None => sess.status,
        };
        base_statuses.insert(sess.id.clone(), base_status);
        if let Some((_, waiting_hint)) = summary_meta
            && waiting_hint
            && !completed_after_update
            && base_status == SessionStatus::Idle
        {
            waiting_subagents_hints.insert(sess.id.clone());
        }
    }

    for sess in &mut sessions {
        let base_status = base_statuses.get(&sess.id).copied().unwrap_or(sess.status);
        let needs_summary = sess.summary.trim().is_empty();
        let needs_activity = sess.agent_type == AgentType::Antigravity
            && base_status == SessionStatus::Running
            && sess.activity.trim().is_empty();
        if (needs_summary || needs_activity)
            && let Some(tx_path) = subagent_transcript_path(paths, &sess.id)
            && let Ok(preview) = extract_transcript_preview(&tx_path)
        {
            if needs_summary && !preview.summary.is_empty() {
                sess.summary = preview.summary;
            }
            if needs_activity && !preview.activity.is_empty() {
                sess.activity = preview.activity;
            }
        }
        if sess.summary.trim().is_empty()
            && let Some(hub_sess) = hub_data.sessions.get(&sess.id)
        {
            let cleaned = clean_session_summary(&hub_sess.summary);
            if !cleaned.is_empty() {
                sess.summary = cleaned;
            }
        }
    }

    attach_discovered_subagents(
        paths,
        &hub_data,
        &local_overrides.deleted_sessions,
        &state_peer_owners,
        &bundle.subagents,
        &top_level_ids,
        &base_statuses,
        &waiting_subagents_hints,
        &mut sessions,
    );

    let projects = collect_projects(effective_projects, &effective_hidden, &sessions);

    let groups = merge_effective_groups(
        std::mem::take(&mut hub_data.groups),
        &local_overrides,
        &projects,
    );
    normalize_session_hierarchy_and_groups(&mut sessions, &groups, &projects);

    Ok(WorkspaceSnapshotWithMeta {
        snapshot: WorkspaceSnapshot {
            projects,
            labels,
            groups,
            sessions,
            warnings,
        },
        base_statuses,
        waiting_subagents_hints,
    })
}

/// Returns the safe `transcript.jsonl` path for `subagent_id` beneath `paths.antigravity_brain_dir`,
/// or `None` if `subagent_id` fails path-traversal validation.
pub fn subagent_transcript_path(paths: &WorkspacePaths, subagent_id: &str) -> Option<PathBuf> {
    let sub_id = subagent_id.trim();
    if !is_safe_brain_dir_component(sub_id) {
        return None;
    }
    Some(
        paths
            .antigravity_brain_dir
            .join(sub_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl"),
    )
}

fn subagent_status_priority(sub: &SubagentInfo) -> u8 {
    if sub.has_pending_permission || sub.status == SessionStatus::WaitingPermission {
        0
    } else if sub.status == SessionStatus::Running {
        1
    } else if sub.status == SessionStatus::Error {
        2
    } else {
        3
    }
}

/// Sorts subagents (`WaitingPermission` -> `Running` -> `Error` -> `Idle`, `updated_at_ms DESC`, `id ASC`)
/// and retains all non-idle subagents plus up to `MAX_IDLE_SUBAGENTS_PER_SESSION` (10) most recent idle ones.
pub fn sort_and_cap_subagents(subagents: &mut Vec<SubagentInfo>) {
    subagents.sort_by(|a, b| {
        subagent_status_priority(a)
            .cmp(&subagent_status_priority(b))
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut idle_kept = 0usize;
    subagents.retain(|item| {
        let is_idle = item.status == SessionStatus::Idle && !item.has_pending_permission;
        if !is_idle {
            return true;
        }
        if idle_kept < MAX_IDLE_SUBAGENTS_PER_SESSION {
            idle_kept = idle_kept.saturating_add(1);
            true
        } else {
            false
        }
    });
}

/// Reconciles `sess.status`, `sess.waiting_subagents`, and fallback `sess.activity` from attached subagents,
/// `base_status`, `has_waiting_hint`, and `had_recently_stopped_subagent`.
pub fn reconcile_parent_subagent_rollup(
    sess: &mut Session,
    base_status: SessionStatus,
    has_waiting_hint: bool,
    had_recently_stopped_subagent: bool,
) {
    let any_waiting_perm = sess
        .subagents
        .iter()
        .any(|sub| sub.has_pending_permission || sub.status == SessionStatus::WaitingPermission);
    if any_waiting_perm {
        sess.waiting_subagents = true;
        sess.status = SessionStatus::WaitingPermission;
        return;
    }

    let first_running_activity = sess
        .subagents
        .iter()
        .find(|sub| sub.status == SessionStatus::Running && !sub.activity.trim().is_empty())
        .map(|sub| format!("{}: {}", sub.name, sub.activity.trim()));
    let any_running = sess
        .subagents
        .iter()
        .any(|sub| sub.status == SessionStatus::Running);
    if any_running {
        sess.waiting_subagents = true;
        sess.status = if base_status == SessionStatus::WaitingPermission {
            SessionStatus::WaitingPermission
        } else {
            SessionStatus::Running
        };
        if sess.activity.trim().is_empty()
            && let Some(sub_activity) = first_running_activity
        {
            sess.activity = sub_activity;
        }
        return;
    }

    if has_waiting_hint && !had_recently_stopped_subagent && base_status == SessionStatus::Idle {
        sess.waiting_subagents = true;
        sess.status = SessionStatus::Running;
        return;
    }

    sess.waiting_subagents = false;
    sess.status = base_status;
    if !matches!(
        sess.status,
        SessionStatus::Running | SessionStatus::WaitingPermission
    ) {
        sess.activity.clear();
    }
}

/// Applies live pending permissions and active `stopped_subagents` guards (within `8s`)
/// to a root session and reconciles its rolled-up status.
pub fn apply_live_subagent_overlay(
    session: &mut Session,
    base_status: SessionStatus,
    has_waiting_hint: bool,
    pending_permissions: &[&PendingPermissionInfo],
    stopped_subagents: &HashMap<String, i64>,
    now_ms: i64,
) {
    let active_stopped_ids: HashSet<&str> = stopped_subagents
        .iter()
        .filter(|(_, stopped_at)| now_ms.saturating_sub(**stopped_at) < SUBAGENT_STOP_GUARD_MS)
        .map(|(id, _)| id.as_str())
        .collect();

    let mut had_recently_stopped_subagent = false;
    let mut stopped_activity_matched = false;
    for sub in &mut session.subagents {
        if active_stopped_ids.contains(sub.id.as_str()) {
            let parent_act = session.activity.trim();
            if !parent_act.is_empty() {
                let sub_name = sub.name.trim();
                let prev_sub_act = sub.activity.trim();
                if (!sub_name.is_empty() && parent_act.starts_with(&format!("{sub_name}: ")))
                    || (!prev_sub_act.is_empty() && parent_act == prev_sub_act)
                {
                    stopped_activity_matched = true;
                }
            }
            sub.status = SessionStatus::Idle;
            sub.has_pending_permission = false;
            sub.summary = "Đã dừng bởi người dùng".to_string();
            sub.activity.clear();
            had_recently_stopped_subagent = true;
        }
    }
    if stopped_activity_matched {
        session.activity.clear();
    }

    let mut first_waiting_summary: Option<(String, String)> = None;
    for perm in pending_permissions {
        if perm.parent_session_id.as_deref().map(str::trim) != Some(session.id.as_str()) {
            continue;
        }
        if active_stopped_ids.contains(perm.session_id.as_str()) {
            had_recently_stopped_subagent = true;
            continue;
        }

        let perm_sub_name = perm
            .subagent_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let perm_summary_trimmed = perm.summary.trim();
        let perm_display_summary = if perm_summary_trimmed.is_empty() {
            String::new()
        } else {
            format!("Chờ duyệt: {perm_summary_trimmed}")
        };

        if let Some(existing) = session
            .subagents
            .iter_mut()
            .find(|sub| sub.id == perm.session_id)
        {
            existing.has_pending_permission = true;
            existing.status = SessionStatus::WaitingPermission;
            existing.activity.clear();
            if let Some(name) = &perm_sub_name
                && (existing.name.trim().is_empty() || existing.name.starts_with("Subagent #"))
            {
                existing.name = name.clone();
            }
            if !perm_display_summary.is_empty() {
                existing.summary = perm_display_summary.clone();
            }
            if perm.created_at_ms > existing.updated_at_ms {
                existing.updated_at_ms = perm.created_at_ms;
            }
            if first_waiting_summary.is_none() && !perm_summary_trimmed.is_empty() {
                first_waiting_summary =
                    Some((existing.name.clone(), perm_summary_trimmed.to_string()));
            }
        } else {
            let fallback_name = perm_sub_name.unwrap_or_else(|| {
                let short_id: String = perm.session_id.chars().take(8).collect();
                format!("Subagent #{short_id}")
            });
            if first_waiting_summary.is_none() && !perm_summary_trimmed.is_empty() {
                first_waiting_summary =
                    Some((fallback_name.clone(), perm_summary_trimmed.to_string()));
            }
            session.subagents.push(SubagentInfo {
                id: perm.session_id.clone(),
                parent_id: session.id.clone(),
                name: fallback_name,
                role: String::new(),
                status: SessionStatus::WaitingPermission,
                summary: perm_display_summary,
                activity: String::new(),
                nesting_depth: 1,
                has_pending_permission: true,
                parent_step_index: None,
                spawn_order: 0,
                updated_at_ms: perm.created_at_ms,
            });
        }
    }

    sort_and_cap_subagents(&mut session.subagents);
    reconcile_parent_subagent_rollup(
        session,
        base_status,
        has_waiting_hint,
        had_recently_stopped_subagent,
    );

    if session.status == SessionStatus::WaitingPermission
        && session.summary.trim().is_empty()
        && let Some((sub_name, perm_summary)) = first_waiting_summary
    {
        session.summary = if sub_name.is_empty() {
            format!("Chờ duyệt: {perm_summary}")
        } else {
            format!("Chờ duyệt ({sub_name}): {perm_summary}")
        };
    }
}

/// Loads transcript messages for `subagent_id` after verifying that it belongs to `parent_session`
/// and passes safe brain directory validation (returning `Ok(None)` otherwise).
pub fn load_subagent_messages_for_parent(
    paths: &WorkspacePaths,
    parent_session: &Session,
    subagent_id: &str,
    now_ms: i64,
) -> Result<Option<(SubagentInfo, Vec<ChatMessage>)>, CoreError> {
    let sub_id = subagent_id.trim();
    let Some(tx_path) = subagent_transcript_path(paths, sub_id) else {
        return Ok(None);
    };

    let mut sub_info =
        if let Some(existing) = parent_session.subagents.iter().find(|s| s.id == sub_id) {
            existing.clone()
        } else {
            let Some(lineage) = resolve_subagent_lineage(&paths.antigravity_summaries_db, sub_id)?
            else {
                return Ok(None);
            };
            if lineage.root_parent_id != parent_session.id {
                return Ok(None);
            }
            let hints = subagent_transcript_path(paths, &parent_session.id)
                .filter(|p| p.exists())
                .map(|p| extract_parent_subagent_hints(&p, &parent_session.id));
            let (name, role) =
                resolve_subagent_display_name(sub_id, &lineage.summary_title, hints.as_ref());
            let raw_summary =
                load_subagent_summary_by_id(&paths.antigravity_summaries_db, sub_id, now_ms)?;
            let (status, updated_at_ms, summary) = match raw_summary {
                Some(raw) => {
                    let fallback_summary = if !raw.title.trim().is_empty()
                        && !raw.title.trim().eq_ignore_ascii_case(&name)
                        && !raw.title.trim().eq_ignore_ascii_case(sub_id)
                    {
                        raw.title.trim().to_string()
                    } else {
                        String::new()
                    };
                    (raw.derived_status, raw.updated_at_ms, fallback_summary)
                }
                None => (SessionStatus::Idle, 0, String::new()),
            };

            SubagentInfo {
                id: sub_id.to_string(),
                parent_id: parent_session.id.clone(),
                name,
                role,
                status,
                summary,
                activity: String::new(),
                nesting_depth: lineage.nesting_depth,
                has_pending_permission: false,
                parent_step_index: None,
                spawn_order: 0,
                updated_at_ms,
            }
        };

    if !tx_path.exists() {
        return Ok(Some((sub_info, Vec::new())));
    }

    let details = parse_subagent_transcript_details(&tx_path, sub_id)?;
    if !details.summary.trim().is_empty() && sub_info.summary != "Đã dừng bởi người dùng"
    {
        sub_info.summary = details.summary;
    }
    if matches!(
        sub_info.status,
        SessionStatus::Running | SessionStatus::WaitingPermission
    ) && !details.activity.trim().is_empty()
    {
        sub_info.activity = details.activity;
    }

    Ok(Some((sub_info, details.messages)))
}

/// Resolves `(root_parent_id, subagent_display_name)` for a runtime subagent `conversation_id`,
/// returning `Ok(None)` for top-level or unknown conversations.
pub fn resolve_subagent_parent_with_name(
    paths: &WorkspacePaths,
    conversation_id: &str,
) -> Result<Option<(String, String)>, CoreError> {
    let sub_id = conversation_id.trim();
    if sub_id.is_empty() {
        return Ok(None);
    }
    let Some(lineage) = resolve_subagent_lineage(&paths.antigravity_summaries_db, sub_id)? else {
        return Ok(None);
    };
    let hints = subagent_transcript_path(paths, &lineage.root_parent_id)
        .filter(|p| p.exists())
        .map(|p| extract_parent_subagent_hints(&p, &lineage.root_parent_id));
    let (display_name, _) =
        resolve_subagent_display_name(sub_id, &lineage.summary_title, hints.as_ref());
    Ok(Some((lineage.root_parent_id, display_name)))
}

/// Lazily loads chat history for a single session, routing multi-agent sessions to `hub.db`
/// and prepending `session_branch` snapshots when loading Antigravity `transcript.jsonl`.
pub fn load_session_messages(
    paths: &WorkspacePaths,
    session: &Session,
) -> Result<Vec<ChatMessage>, CoreError> {
    load_session_messages_with_store(paths, session, None)
}

/// Lazily loads chat history for a single session, prioritizing `state.db` branch snapshots
/// over `hub.db` and returning Antigravity branch snapshots even before `transcript.jsonl` exists.
/// Applies stored `session_msg_attachments` bindings so prompt attachment chips/thumbnails
/// are rehydrated onto matching user messages.
pub fn load_session_messages_with_store(
    paths: &WorkspacePaths,
    session: &Session,
    store: Option<&SettingsStore>,
) -> Result<Vec<ChatMessage>, CoreError> {
    let sid = session.id.trim();
    if sid.is_empty() {
        return Ok(Vec::new());
    }

    let mut messages = load_session_messages_raw(paths, session, store)?;
    let bindings = crate::attachments::load_message_attachment_bindings(store, &paths.hub_db, sid)?;
    crate::attachments::rehydrate_message_attachments(&mut messages, &bindings);
    Ok(messages)
}

pub(crate) fn load_session_messages_raw(
    paths: &WorkspacePaths,
    session: &Session,
    store: Option<&SettingsStore>,
) -> Result<Vec<ChatMessage>, CoreError> {
    let sid = session.id.trim();

    let state_meta_is_multi = store
        .and_then(|s| {
            crate::handoff::load_session_agent_meta(s, sid)
                .ok()
                .flatten()
        })
        .is_some_and(|meta| meta.is_multi_agent());
    if session.is_multi_agent || state_meta_is_multi {
        if let Some(store) = store {
            let ledger = crate::handoff::load_multi_agent_messages(store, sid);
            if !ledger.is_empty() {
                return Ok(ledger);
            }
        }
        return load_hub_messages(&paths.hub_db, sid);
    }

    // Only app-created sessions (ids with the owning agent's prefix) live in `agent_store`;
    // hub-backed sessions of the same agent type (e.g. legacy Cursor ids) stay on `hub.db`.
    let is_app_managed = crate::agent_store::agent_type_from_session_id(sid)
        .is_some_and(|derived| derived == session.agent_type);
    if is_app_managed && session.agent_type != AgentType::Antigravity {
        return Ok(match store {
            Some(store) => crate::agent_store::load_agent_messages(store, sid),
            None => Vec::new(),
        });
    }

    if session.agent_type == AgentType::Antigravity
        && let Some(tx_path) = subagent_transcript_path(paths, sid)
    {
        let tx_msgs = if tx_path.exists() {
            parse_transcript(&tx_path, sid)?
        } else {
            Vec::new()
        };

        let state_snaps = match store {
            Some(store) => load_state_branch_snapshots(store, sid)?,
            None => None,
        };
        if let Some(mut snaps) = state_snaps {
            if !tx_msgs.is_empty() || !snaps.is_empty() {
                snaps.extend(tx_msgs);
                return Ok(snaps);
            }
        } else if !tx_msgs.is_empty() {
            let mut combined = load_hub_branch_snapshots(&paths.hub_db, sid)?;
            combined.extend(tx_msgs);
            return Ok(combined);
        }
    }

    load_hub_messages(&paths.hub_db, sid)
}

fn is_safe_brain_dir_component(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id != "."
        && session_id != ".."
        && !session_id.contains('/')
        && !session_id.contains('\\')
}

fn load_summaries_bundle_with_fallback(
    db_path: &Path,
    now_ms: i64,
    warnings: &mut Vec<String>,
) -> (AntigravitySummariesBundle, bool) {
    if !db_path.exists() {
        warnings.push(format!(
            "antigravity conversation_summaries.db not found at {}",
            db_path.display()
        ));
        return (AntigravitySummariesBundle::default(), false);
    }

    match load_conversation_summaries_and_subagents(
        db_path,
        DEFAULT_SUMMARY_LIMIT,
        DEFAULT_SUBAGENT_SUMMARY_LIMIT,
        now_ms,
    ) {
        Ok(bundle) => (bundle, true),
        Err(err) => {
            warnings.push(format!(
                "failed to read antigravity conversation_summaries.db at {}: {err}",
                db_path.display()
            ));
            (AntigravitySummariesBundle::default(), false)
        }
    }
}

fn resolve_anchored_subagent_hint<'a>(
    conv_id: &str,
    parent_links: &HashMap<String, String>,
    hints: &'a HashMap<String, SubagentHint>,
) -> Option<(&'a SubagentHint, bool)> {
    let mut cur = conv_id.trim();
    if cur.is_empty() {
        return None;
    }
    if let Some(hint) = hints
        .get(&cur.to_ascii_lowercase())
        .or_else(|| hints.get(cur))
    {
        return Some((hint, false));
    }

    let mut visited: HashSet<&str> = HashSet::new();
    for _ in 0..MAX_SUBAGENT_LINEAGE_DEPTH {
        if !visited.insert(cur) {
            return None;
        }
        let parent = parent_links
            .get(cur)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        if let Some(hint) = hints
            .get(&parent.to_ascii_lowercase())
            .or_else(|| hints.get(parent))
        {
            return Some((hint, true));
        }
        cur = parent;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn attach_discovered_subagents(
    paths: &WorkspacePaths,
    hub_data: &HubData,
    local_deleted: &HashSet<String>,
    state_peer_owners: &HashMap<String, String>,
    raw_subagents: &[RawSubagentSummary],
    top_level_ids: &HashSet<String>,
    base_statuses: &HashMap<String, SessionStatus>,
    waiting_subagents_hints: &HashSet<String>,
    sessions: &mut [Session],
) {
    let visible_ids: HashSet<String> = sessions.iter().map(|s| s.id.clone()).collect();
    let mut parent_links: HashMap<String, String> = HashMap::with_capacity(raw_subagents.len());
    for raw in raw_subagents {
        let parent = raw.parent_conversation_id.trim();
        if !parent.is_empty() {
            parent_links.insert(raw.conversation_id.clone(), parent.to_string());
        }
    }

    let eligible_not_fully_idle: HashSet<&str> = raw_subagents
        .iter()
        .filter(|raw| {
            raw.derived_status == SessionStatus::Idle
                && raw.status == "CASCADE_RUN_STATUS_IDLE"
                && raw.not_fully_idle
        })
        .map(|raw| raw.conversation_id.as_str())
        .collect();

    let mut running_queue: VecDeque<(&str, usize)> = raw_subagents
        .iter()
        .filter(|raw| raw.derived_status == SessionStatus::Running)
        .map(|raw| (raw.conversation_id.as_str(), 0usize))
        .collect();
    let mut visited_running: HashSet<&str> = running_queue.iter().map(|(id, _)| *id).collect();
    let mut active_subagent_parents: HashSet<String> = HashSet::new();
    while let Some((cur_id, depth)) = running_queue.pop_front() {
        if depth >= MAX_SUBAGENT_LINEAGE_DEPTH {
            continue;
        }
        let Some(parent_id) = parent_links.get(cur_id).map(String::as_str) else {
            continue;
        };
        active_subagent_parents.insert(parent_id.to_string());
        if eligible_not_fully_idle.contains(parent_id) && visited_running.insert(parent_id) {
            running_queue.push_back((parent_id, depth.saturating_add(1)));
        }
    }

    let mut grouped: HashMap<String, Vec<&RawSubagentSummary>> = HashMap::new();
    for raw in raw_subagents {
        if is_excluded_session_id(
            hub_data,
            local_deleted,
            state_peer_owners,
            &raw.conversation_id,
        ) {
            continue;
        }
        let Some(root_id) =
            resolve_root_parent_id(&raw.conversation_id, &parent_links, top_level_ids)
        else {
            continue;
        };
        if !visible_ids.contains(&root_id) {
            continue;
        }
        grouped.entry(root_id).or_default().push(raw);
    }

    for sess in sessions.iter_mut() {
        if let Some(raw_subs) = grouped.remove(&sess.id) {
            let hints = subagent_transcript_path(paths, &sess.id)
                .filter(|p| p.exists())
                .map(|p| extract_parent_subagent_hints(&p, &sess.id));

            let mut subs = Vec::with_capacity(raw_subs.len());
            for raw in raw_subs {
                let (name, role) =
                    resolve_subagent_display_name(&raw.conversation_id, &raw.title, hints.as_ref());
                let status = if raw.derived_status == SessionStatus::Idle
                    && raw.status == "CASCADE_RUN_STATUS_IDLE"
                    && raw.not_fully_idle
                    && active_subagent_parents.contains(&raw.conversation_id)
                {
                    SessionStatus::Running
                } else {
                    raw.derived_status
                };

                let mut summary = String::new();
                let mut activity = String::new();
                if matches!(
                    status,
                    SessionStatus::Running | SessionStatus::WaitingPermission
                ) && let Some(tx_path) = subagent_transcript_path(paths, &raw.conversation_id)
                    && tx_path.exists()
                    && let Ok(details) =
                        parse_subagent_transcript_details(&tx_path, &raw.conversation_id)
                {
                    summary = details.summary.trim().to_string();
                    activity = details.activity.trim().to_string();
                }

                let raw_title = raw.title.trim();
                if summary.is_empty()
                    && !raw_title.is_empty()
                    && !raw_title.eq_ignore_ascii_case(&name)
                    && !raw_title.eq_ignore_ascii_case(&raw.conversation_id)
                {
                    summary = raw_title.to_string();
                }

                let (parent_step_index, spawn_order) = if !sess.is_multi_agent
                    && let Some(hints_map) = hints.as_ref()
                    && let Some((hint, is_inherited)) = resolve_anchored_subagent_hint(
                        &raw.conversation_id,
                        &parent_links,
                        hints_map,
                    ) {
                    let order = if is_inherited {
                        hint.spawn_order
                            .saturating_add(1000)
                            .saturating_add(raw.nesting_depth)
                    } else {
                        hint.spawn_order
                    };
                    (Some(hint.step_index), order)
                } else {
                    (None, 0)
                };

                subs.push(SubagentInfo {
                    id: raw.conversation_id.clone(),
                    parent_id: sess.id.clone(),
                    name,
                    role,
                    status,
                    summary,
                    activity,
                    nesting_depth: raw.nesting_depth,
                    has_pending_permission: false,
                    parent_step_index,
                    spawn_order,
                    updated_at_ms: raw.updated_at_ms,
                });
            }

            sort_and_cap_subagents(&mut subs);
            sess.subagents = subs;
        }

        let base_status = base_statuses.get(&sess.id).copied().unwrap_or(sess.status);
        let has_waiting_hint = waiting_subagents_hints.contains(&sess.id);
        reconcile_parent_subagent_rollup(sess, base_status, has_waiting_hint, false);
    }
}

fn merge_sessions(
    hub_data: &HubData,
    local_deleted: &HashSet<String>,
    state_peer_owners: &HashMap<String, String>,
    summaries: Vec<ConversationSummary>,
    summaries_available: bool,
) -> HashMap<String, Session> {
    let mut merged = HashMap::new();

    for (id, sess) in &hub_data.sessions {
        if is_excluded_session_id(hub_data, local_deleted, state_peer_owners, id) {
            continue;
        }
        if sess.agent_type == AgentType::Antigravity
            && !hub_data.multi_agent_sessions.contains(id)
            && summaries_available
        {
            continue;
        }
        merged.insert(id.clone(), sess.clone());
    }

    for summary in summaries {
        if is_excluded_session_id(
            hub_data,
            local_deleted,
            state_peer_owners,
            &summary.conversation_id,
        ) {
            continue;
        }
        if let Some(existing) = merged.get_mut(&summary.conversation_id) {
            backfill_session_from_summary(existing, &summary);
        } else {
            let id = summary.conversation_id.clone();
            merged.insert(
                id,
                Session {
                    id: summary.conversation_id,
                    agent_type: AgentType::Antigravity,
                    workspace_path: summary.primary_workspace_path,
                    project_name: summary.primary_project_name,
                    title: summary.title,
                    status: summary.status,
                    lifecycle_state: None,
                    updated_at_ms: summary.updated_at_ms,
                    ..Session::default()
                },
            );
        }
    }

    merged
}

fn is_excluded_session_id(
    hub_data: &HubData,
    local_deleted: &HashSet<String>,
    state_peer_owners: &HashMap<String, String>,
    session_id: &str,
) -> bool {
    hub_data.deleted_sessions.contains(session_id)
        || local_deleted.contains(session_id)
        || hub_data.peer_owner.contains_key(session_id)
        || state_peer_owners.contains_key(session_id)
}

fn apply_state_agent_meta_overlay(sess: &mut Session, meta: &crate::handoff::SessionAgentMeta) {
    if meta.is_multi_agent() {
        sess.is_multi_agent = true;
    }
    if let Some(active_agent) = &meta.active_agent {
        sess.agent_type = active_agent.clone();
    }
    if let Some(agent_model) = meta.model_for_agent(&sess.agent_type) {
        sess.model = agent_model;
    } else if !meta.model.trim().is_empty() {
        sess.model = meta.model.trim().to_string();
    } else if meta.is_multi_agent() {
        sess.model.clear();
    }
    if meta.updated_at_ms > sess.updated_at_ms {
        sess.updated_at_ms = meta.updated_at_ms;
    }
}

fn backfill_session_from_summary(sess: &mut Session, summary: &ConversationSummary) {
    if sess.title.trim().is_empty() && !summary.title.trim().is_empty() {
        sess.title = summary.title.clone();
    }
    if sess.workspace_path.trim().is_empty() && !summary.primary_workspace_path.trim().is_empty() {
        sess.workspace_path = summary.primary_workspace_path.clone();
    }
    if sess.project_name.trim().is_empty() && !summary.primary_project_name.trim().is_empty() {
        sess.project_name = summary.primary_project_name.clone();
    }
    if sess.updated_at_ms == 0 && summary.updated_at_ms > 0 {
        sess.updated_at_ms = summary.updated_at_ms;
    }
}

fn apply_session_overlays(sess: &mut Session, hub_data: &HubData) {
    if let Some(title) = hub_data.session_titles.get(&sess.id) {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            sess.title = trimmed.to_string();
        }
    }

    if let Some(proj_override) = hub_data.session_projects.get(&sess.id) {
        sess.workspace_path = proj_override.workspace_path.clone();
        sess.project_name = proj_override.project_name.clone();
    }

    if let Some(&pin_ms) = hub_data.session_pins.get(&sess.id) {
        sess.pinned_at_ms = Some(pin_ms);
    }

    if let Some(label_ids) = hub_data.session_labels.get(&sess.id) {
        sess.label_ids = label_ids.clone();
    }

    if let Some(group_id) = hub_data.session_groups.get(&sess.id) {
        sess.group_id = group_id.clone();
    }

    if let Some(&lifecycle) = hub_data.session_lifecycles.get(&sess.id) {
        sess.lifecycle_state = Some(lifecycle);
    }

    if let Some(parent_id) = hub_data.session_parents.get(&sess.id)
        && !hub_data.deleted_sessions.contains(parent_id)
        && parent_id != &sess.id
    {
        sess.parent_session_id = parent_id.clone();
    }
    if !sess.parent_session_id.is_empty()
        && (hub_data.deleted_sessions.contains(&sess.parent_session_id)
            || sess.parent_session_id == sess.id)
    {
        sess.parent_session_id.clear();
    }

    if let Some(origin) = hub_data.session_branch_origins.get(&sess.id) {
        sess.branch_origin = Some(origin.clone());
    }

    if let Some(&completed_ms) = hub_data.session_completed_at.get(&sess.id) {
        sess.last_completed_at_ms = Some(completed_ms);
        if completed_ms > 0
            && sess.status == SessionStatus::Running
            && completed_ms >= sess.updated_at_ms
        {
            sess.status = SessionStatus::Idle;
            sess.activity.clear();
        }
    }

    if let Some(meta) = hub_data.session_agent_meta.get(&sess.id) {
        sess.is_multi_agent =
            meta.is_multi_agent || hub_data.multi_agent_sessions.contains(&sess.id);
        if let Some(active_agent) = &meta.active_agent {
            sess.agent_type = active_agent.clone();
        }
        if let Some(agent_model) = meta
            .model_by_agent
            .get(sess.agent_type.as_str())
            .map(|m| m.trim())
            .filter(|m| !m.is_empty())
        {
            sess.model = agent_model.to_string();
        } else if !meta.model.is_empty() {
            sess.model = meta.model.clone();
        }
    } else if hub_data.multi_agent_sessions.contains(&sess.id) {
        sess.is_multi_agent = true;
    }

    if sess.project_name.trim().is_empty() && !sess.workspace_path.trim().is_empty() {
        sess.project_name = workspace_basename(&sess.workspace_path);
    }

    if sess.title.trim().is_empty() {
        sess.title = resolve_base_title_or_fallback("", &sess.id);
    }
}

/// Returns the sorted list of currently effective hidden project keys after overlaying
/// `state.db` `hidden_project` overrides onto read-only `hub.db`.
pub fn effective_hidden_projects_list(
    paths: &WorkspacePaths,
    store: Option<&SettingsStore>,
) -> Result<Vec<String>, CoreError> {
    let hub_data = read_hub_data(&paths.hub_db)?;
    let local_overrides = if let Some(store) = store {
        read_state_overrides(store)?.0
    } else {
        StateOverrides::default()
    };
    let mut keys: Vec<String> =
        effective_hidden_projects(&hub_data.hidden_projects, &local_overrides)
            .into_iter()
            .collect();
    keys.sort();
    Ok(keys)
}

pub(crate) fn is_project_hidden(
    hidden_projects: &HashSet<String>,
    project_name: &str,
    workspace_path: &str,
) -> bool {
    if hidden_projects.is_empty() {
        return false;
    }

    let name_key = project_name.trim().to_lowercase();
    if !name_key.is_empty() && hidden_projects.contains(&name_key) {
        return true;
    }

    let ws_trimmed = workspace_path.trim();
    if ws_trimmed.is_empty() {
        return false;
    }

    if hidden_projects.contains(&ws_trimmed.to_lowercase()) {
        return true;
    }

    let ws_stripped = ws_trimmed.trim_end_matches('/');
    if !ws_stripped.is_empty() && hidden_projects.contains(&ws_stripped.to_lowercase()) {
        return true;
    }

    let base_key = workspace_basename(ws_trimmed).to_lowercase();
    !base_key.is_empty() && hidden_projects.contains(&base_key)
}

fn dedupe_agy_placeholders(sessions: Vec<Session>) -> Vec<Session> {
    let real_keys: HashSet<(String, String)> = sessions
        .iter()
        .filter(|sess| !sess.id.starts_with("agy-"))
        .map(session_dedupe_key)
        .collect();

    if real_keys.is_empty() {
        return sessions;
    }

    sessions
        .into_iter()
        .filter(|sess| {
            !sess.id.starts_with("agy-") || !real_keys.contains(&session_dedupe_key(sess))
        })
        .collect()
}

fn session_dedupe_key(sess: &Session) -> (String, String) {
    (
        sess.project_name.trim().to_lowercase(),
        sess.title.trim().to_lowercase(),
    )
}

fn collect_projects(
    registered_projects: HashMap<String, Project>,
    hidden_projects: &HashSet<String>,
    sessions: &[Session],
) -> Vec<Project> {
    let mut projects = Vec::new();
    let mut name_to_index: HashMap<String, usize> = HashMap::new();
    let mut path_to_index: HashMap<String, usize> = HashMap::new();

    let mut sorted_registered: Vec<Project> = registered_projects.into_values().collect();
    sorted_registered.sort_by(|a, b| compare_name_then_id(&a.name, &a.id, &b.name, &b.id));

    for proj in sorted_registered {
        if is_project_hidden(hidden_projects, &proj.name, &proj.path) {
            continue;
        }
        let name_key = proj.name.trim().to_lowercase();
        let path_key = crate::metadata::normalize_project_path(&proj.path);
        let idx = projects.len();
        projects.push(proj);
        if !name_key.is_empty() {
            name_to_index.entry(name_key).or_insert(idx);
        }
        if !path_key.is_empty() {
            path_to_index.entry(path_key).or_insert(idx);
        }
    }

    for sess in sessions {
        let pname = sess.project_name.trim();
        let sess_proj_path = crate::metadata::effective_session_project_path(sess);
        let sess_path_key = crate::metadata::normalize_project_path(sess_proj_path);
        if is_project_hidden(hidden_projects, pname, sess_proj_path) {
            continue;
        }
        if !sess_path_key.is_empty() && path_to_index.contains_key(&sess_path_key) {
            continue;
        }
        if pname.is_empty() {
            continue;
        }
        let name_key = pname.to_lowercase();
        if let Some(&idx) = name_to_index.get(&name_key) {
            if projects[idx].path.trim().is_empty() && !sess_proj_path.trim().is_empty() {
                projects[idx].path = sess_proj_path.to_string();
                if !sess_path_key.is_empty() {
                    path_to_index.entry(sess_path_key).or_insert(idx);
                }
            }
            continue;
        }

        let idx = projects.len();
        name_to_index.insert(name_key.clone(), idx);
        if !sess_path_key.is_empty() {
            path_to_index.entry(sess_path_key).or_insert(idx);
        }
        projects.push(Project {
            id: format!("inferred:{name_key}"),
            name: pname.to_string(),
            path: sess_proj_path.to_string(),
            source: PROJECT_SOURCE_INFERRED.to_string(),
            ..Project::default()
        });
    }

    projects.sort_by(|a, b| compare_name_then_id(&a.name, &a.id, &b.name, &b.id));
    projects
}

pub(crate) fn workspace_basename(raw_path: &str) -> String {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = trimmed.trim_end_matches('/');
    if stripped.is_empty() {
        return "/".to_string();
    }
    Path::new(stripped)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(stripped)
        .to_string()
}

pub(crate) fn compare_name_then_id(
    a_name: &str,
    a_id: &str,
    b_name: &str,
    b_id: &str,
) -> std::cmp::Ordering {
    a_name
        .to_lowercase()
        .cmp(&b_name.to_lowercase())
        .then_with(|| a_id.cmp(b_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AgentType, Session, SessionLifecycleState, SessionStatus};
    use rusqlite::Connection;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempHome {
        path: PathBuf,
    }

    impl TempHome {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-workspace-{}-{}-{}",
                std::process::id(),
                seq,
                label
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self { path: dir }
        }

        fn path(&self) -> &std::path::Path {
            &self.path
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn create_hub_db(path: &std::path::Path) -> Connection {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE kv_records (
                bucket TEXT NOT NULL,
                id TEXT NOT NULL,
                payload TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (bucket, id)
            );",
        )
        .unwrap();
        conn
    }

    fn insert_kv(conn: &Connection, bucket: &str, id: &str, payload: &str) {
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload, updated_at) VALUES (?1, ?2, ?3, '2026-12-09T11:30:00Z')",
            (bucket, id, payload),
        )
        .unwrap();
    }

    fn create_summaries_db(path: &std::path::Path) -> Connection {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                workspace_uris TEXT,
                status TEXT,
                project_id TEXT,
                parent_conversation_id TEXT,
                nesting_depth INTEGER,
                not_fully_idle INTEGER,
                killed INTEGER,
                last_modified_time
            );",
        )
        .unwrap();
        conn
    }

    #[test]
    fn merges_hub_and_summaries_with_precedence_overlays_and_filters() {
        let home = TempHome::new("merge");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "project",
                "p-alpha",
                r#"{"id":"p-alpha","name":"Alpha","path":"/ws/alpha","nodeId":"n1","source":"local"}"#,
            );
            insert_kv(
                &conn,
                "project",
                "p-secret",
                r#"{"id":"p-secret","name":"Secret-Proj","path":"/ws/secret-proj","nodeId":"n1","source":"local"}"#,
            );
            insert_kv(&conn, "hidden_project", "secret-proj", "true");
            insert_kv(
                &conn,
                "session_label_def",
                "lbl-1",
                r#"{"id":"lbl-1","name":"Bug","color":"red"}"#,
            );

            // Stale running non-multi-agent Antigravity session (must be superseded by summary).
            insert_kv(
                &conn,
                "session",
                "s-agy",
                r#"{"id":"s-agy","agentType":"antigravity","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Stale Hub Title","status":"running","updatedAt":1796815000}"#,
            );
            // Multi-agent Antigravity session (must stay anchored to hub.db).
            insert_kv(
                &conn,
                "session",
                "s-multi",
                r#"{"id":"s-multi","agentType":"antigravity","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Multi Agent Lead","status":"running","updatedAt":1796815850}"#,
            );
            insert_kv(
                &conn,
                "session_agent_meta",
                "s-multi",
                r#"{"peerSessions":["s-peer"]}"#,
            );
            // Peer session (must be excluded via peer_owner).
            insert_kv(
                &conn,
                "session",
                "s-peer",
                r#"{"id":"s-peer","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Peer Worker","status":"idle","updatedAt":1796815860}"#,
            );
            // Cursor / Grok Build session (must survive with inferred project).
            insert_kv(
                &conn,
                "session",
                "s-grok",
                r#"{"id":"s-grok","agentType":"cursor","workspacePath":"/ws/grok-repo","projectName":"grok-repo","title":"Grok Build Task","status":"waiting_permission","updatedAt":1796815840}"#,
            );
            // Deleted session (must be excluded).
            insert_kv(
                &conn,
                "session",
                "s-del",
                r#"{"id":"s-del","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Deleted Task","status":"idle","updatedAt":1796815900}"#,
            );
            insert_kv(
                &conn,
                "deleted_session",
                "s-del",
                r#"{"deletedAt":"2026-12-09T11:30:00Z"}"#,
            );
            // Hidden project session (must be excluded).
            insert_kv(
                &conn,
                "session",
                "s-hidden",
                r#"{"id":"s-hidden","agentType":"opencode","workspacePath":"/ws/secret-proj","projectName":"Secret-Proj","title":"Secret Task","status":"idle","updatedAt":1796815950}"#,
            );
            // Duplicate agy-* placeholder matching s-agy's (project, title).
            insert_kv(
                &conn,
                "session",
                "agy-dup",
                r#"{"id":"agy-dup","agentType":"antigravity","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Custom Agy Title","status":"running","updatedAt":1796815700}"#,
            );

            // Overlays targeting s-agy.
            insert_kv(
                &conn,
                "session_title",
                "s-agy",
                r#"{"title":"Custom Agy Title"}"#,
            );
            insert_kv(&conn, "session_pin", "s-agy", r#"{"pinnedAt":1796815990}"#);
            insert_kv(
                &conn,
                "session_labels",
                "s-agy",
                r#"{"labelIds":["lbl-1"]}"#,
            );
            insert_kv(
                &conn,
                "session_lifecycle",
                "s-agy",
                r#"{"state":"on_hold"}"#,
            );
            insert_kv(
                &conn,
                "session_completed_at",
                "s-agy",
                r#"{"completedAt":"2026-12-09T11:32:00Z"}"#,
            );
        }

        {
            let conn = create_summaries_db(&paths.antigravity_summaries_db);
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "s-agy",
                    "Summary Title",
                    r#"["file:///ws/alpha"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    "p1",
                    "",
                    0_i64,
                    0_i64,
                    0_i64,
                    1_796_815_900_000_i64,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "s-new",
                    "Summary Only Session",
                    r#"["file:///ws/zeta-repo/"]"#,
                    "CASCADE_RUN_STATUS_RUNNING",
                    "p2",
                    "",
                    0_i64,
                    0_i64,
                    0_i64,
                    1_796_816_000_000_i64,
                ),
            )
            .unwrap();
            // Even if summaries also has an entry for s-multi, hub.db remains authoritative.
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "s-multi",
                    "Ignored Summary Title",
                    r#"["file:///ws/ignored"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    "p1",
                    "",
                    0_i64,
                    0_i64,
                    0_i64,
                    1_796_815_999_000_i64,
                ),
            )
            .unwrap();
        }

        let snapshot = load_workspace_snapshot(&paths, now_ms).unwrap();
        assert!(snapshot.warnings.is_empty());

        let ids: Vec<&str> = snapshot.sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["s-new", "s-agy", "s-multi", "s-grok"]);

        let s_agy = &snapshot.sessions[1];
        assert_eq!(s_agy.status, SessionStatus::Idle);
        assert_eq!(s_agy.title, "Custom Agy Title");
        assert_eq!(s_agy.pinned_at_ms, Some(1_796_815_990_000));
        assert_eq!(s_agy.label_ids, vec!["lbl-1"]);
        assert_eq!(s_agy.lifecycle_state, Some(SessionLifecycleState::OnHold));
        assert_eq!(s_agy.last_completed_at_ms, Some(1_796_815_920_000));
        assert_eq!(s_agy.updated_at_ms, 1_796_815_900_000);

        let s_multi = &snapshot.sessions[2];
        assert_eq!(s_multi.status, SessionStatus::Running);
        assert_eq!(s_multi.title, "Multi Agent Lead");
        assert_eq!(s_multi.workspace_path, "/ws/alpha");
        assert_eq!(s_multi.updated_at_ms, 1_796_815_850_000);

        let s_grok = &snapshot.sessions[3];
        assert_eq!(s_grok.agent_type, AgentType::Cursor);
        assert_eq!(s_grok.status, SessionStatus::WaitingPermission);

        let proj_names: Vec<&str> = snapshot.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(proj_names, vec!["Alpha", "grok-repo", "zeta-repo"]);
        assert_eq!(snapshot.projects[0].source, "local");
        assert_eq!(snapshot.projects[1].id, "inferred:grok-repo");
        assert_eq!(snapshot.projects[1].source, "inferred");
        assert_eq!(snapshot.projects[2].id, "inferred:zeta-repo");
        assert_eq!(snapshot.projects[2].path, "/ws/zeta-repo");
        assert_eq!(snapshot.labels.len(), 1);
        assert_eq!(snapshot.labels[0].name, "Bug");
    }

    #[test]
    fn apply_session_overlays_clears_stale_running_when_completed_at_is_newer() {
        let mut hub_data = HubData::default();
        hub_data
            .session_completed_at
            .insert("s-stale".to_string(), 1_797_844_674_000);
        hub_data
            .session_completed_at
            .insert("s-rerun".to_string(), 1_797_844_600_000);

        // Stale Running session: completedAt (09:17:54Z) >= updatedAt (09:17:38Z).
        let mut stale = Session {
            id: "s-stale".to_string(),
            status: SessionStatus::Running,
            activity: "Finalize merge and merge into main".to_string(),
            updated_at_ms: 1_797_844_658_000,
            ..Session::default()
        };
        apply_session_overlays(&mut stale, &hub_data);
        assert_eq!(stale.last_completed_at_ms, Some(1_797_844_674_000));
        assert_eq!(stale.status, SessionStatus::Idle);
        assert!(stale.activity.is_empty());

        // Actively re-running session: updatedAt > previous completedAt.
        let mut rerun = Session {
            id: "s-rerun".to_string(),
            status: SessionStatus::Running,
            activity: "Running new turn".to_string(),
            updated_at_ms: 1_797_844_658_000,
            ..Session::default()
        };
        apply_session_overlays(&mut rerun, &hub_data);
        assert_eq!(rerun.last_completed_at_ms, Some(1_797_844_600_000));
        assert_eq!(rerun.status, SessionStatus::Running);
        assert_eq!(rerun.activity, "Running new turn");
    }

    #[test]
    fn load_workspace_snapshot_with_meta_clears_stale_running_and_waiting_hint_when_completed_at_is_newer()
     {
        let home = TempHome::new("stale-running-summary");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_797_844_700_000;
        let updated_ms: i64 = 1_797_844_658_000;
        let newer_completed_ms: i64 = 1_797_844_674_000;
        let older_completed_ms: i64 = 1_797_844_600_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "session_completed_at",
                "root-stale-run",
                &format!(r#"{{"completedAt":{newer_completed_ms}}}"#),
            );
            insert_kv(
                &conn,
                "session_completed_at",
                "root-stale-wait",
                &format!(r#"{{"completedAt":{newer_completed_ms}}}"#),
            );
            insert_kv(
                &conn,
                "session_completed_at",
                "root-active-rerun",
                &format!(r#"{{"completedAt":{older_completed_ms}}}"#),
            );
        }

        {
            let conn = create_summaries_db(&paths.antigravity_summaries_db);
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, 'p1', '', 0, ?5, 0, ?6)",
                (
                    "root-stale-run",
                    "Stale Running",
                    r#"["file:///ws/repo"]"#,
                    "CASCADE_RUN_STATUS_RUNNING",
                    0_i64,
                    updated_ms,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, 'p1', '', 0, ?5, 0, ?6)",
                (
                    "root-stale-wait",
                    "Stale Waiting",
                    r#"["file:///ws/repo"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    1_i64,
                    updated_ms,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, 'p1', '', 0, ?5, 0, ?6)",
                (
                    "root-active-rerun",
                    "Active Rerun",
                    r#"["file:///ws/repo"]"#,
                    "CASCADE_RUN_STATUS_RUNNING",
                    0_i64,
                    updated_ms,
                ),
            )
            .unwrap();
        }

        let meta = load_workspace_snapshot_with_meta(&paths, None, now_ms).unwrap();
        let sessions: HashMap<&str, &Session> = meta
            .snapshot
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();

        assert_eq!(
            meta.base_statuses.get("root-stale-run").copied(),
            Some(SessionStatus::Idle)
        );
        assert_eq!(sessions["root-stale-run"].status, SessionStatus::Idle);
        assert!(!sessions["root-stale-run"].waiting_subagents);
        assert!(sessions["root-stale-run"].activity.is_empty());

        assert_eq!(
            meta.base_statuses.get("root-stale-wait").copied(),
            Some(SessionStatus::Idle)
        );
        assert!(!meta.waiting_subagents_hints.contains("root-stale-wait"));
        assert_eq!(sessions["root-stale-wait"].status, SessionStatus::Idle);
        assert!(!sessions["root-stale-wait"].waiting_subagents);

        assert_eq!(
            meta.base_statuses.get("root-active-rerun").copied(),
            Some(SessionStatus::Running)
        );
        assert_eq!(sessions["root-active-rerun"].status, SessionStatus::Running);
    }

    #[test]
    fn load_workspace_snapshot_with_meta_respects_state_db_session_completed_at() {
        let home = TempHome::new("state-db-completed-at");
        let paths = WorkspacePaths::from_home(home.path());
        let store = SettingsStore::open(home.path().join(".agent-desk/state.db")).unwrap();

        let now_ms = 1_797_845_000_000_i64;
        let updated_ms = now_ms - 5_000;

        {
            let conn = create_summaries_db(&paths.antigravity_summaries_db);
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, 'p1', '', 0, ?5, 0, ?6)",
                (
                    "root-stale-run",
                    "Stale Running",
                    r#"["file:///ws/repo"]"#,
                    "CASCADE_RUN_STATUS_RUNNING",
                    0_i64,
                    updated_ms,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, 'p1', '', 0, ?5, 0, ?6)",
                (
                    "root-stale-wait",
                    "Stale Waiting",
                    r#"["file:///ws/repo"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    1_i64,
                    updated_ms,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, 'p1', '', 0, ?5, 0, ?6)",
                (
                    "root-active-rerun",
                    "Active Rerun",
                    r#"["file:///ws/repo"]"#,
                    "CASCADE_RUN_STATUS_RUNNING",
                    0_i64,
                    updated_ms,
                ),
            )
            .unwrap();
        }

        crate::metadata::set_session_completed_at(
            &store,
            "root-stale-run",
            Some(updated_ms + 500),
            updated_ms + 500,
        )
        .unwrap();
        crate::metadata::set_session_completed_at(
            &store,
            "root-stale-wait",
            Some(updated_ms),
            updated_ms,
        )
        .unwrap();
        crate::metadata::set_session_completed_at(
            &store,
            "root-active-rerun",
            Some(updated_ms - 500),
            updated_ms - 500,
        )
        .unwrap();

        let meta = load_workspace_snapshot_with_meta(&paths, Some(&store), now_ms).unwrap();
        let sessions: HashMap<&str, &Session> = meta
            .snapshot
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();

        assert_eq!(
            meta.base_statuses.get("root-stale-run").copied(),
            Some(SessionStatus::Idle)
        );
        assert_eq!(sessions["root-stale-run"].status, SessionStatus::Idle);
        assert_eq!(
            sessions["root-stale-run"].last_completed_at_ms,
            Some(updated_ms + 500)
        );
        assert!(!sessions["root-stale-run"].waiting_subagents);

        assert_eq!(
            meta.base_statuses.get("root-stale-wait").copied(),
            Some(SessionStatus::Idle)
        );
        assert!(!meta.waiting_subagents_hints.contains("root-stale-wait"));
        assert_eq!(sessions["root-stale-wait"].status, SessionStatus::Idle);
        assert!(!sessions["root-stale-wait"].waiting_subagents);

        assert_eq!(
            meta.base_statuses.get("root-active-rerun").copied(),
            Some(SessionStatus::Running)
        );
        assert_eq!(sessions["root-active-rerun"].status, SessionStatus::Running);
    }

    #[test]
    fn load_session_messages_prefers_transcript_for_antigravity_and_falls_back_to_hub() {
        let home = TempHome::new("messages");
        let paths = WorkspacePaths::from_home(home.path());

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "message",
                "s-agy-tx:0",
                r#"{"id":"m-hub-stale","sessionId":"s-agy-tx","stepIndex":0,"role":"user","content":"hub stale message"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-agy-fallback:0",
                r#"{"id":"m-agy-fb","sessionId":"s-agy-fallback","stepIndex":0,"role":"user","content":"hub fallback message"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-agy-empty-tx:0",
                r#"{"id":"m-agy-empty","sessionId":"s-agy-empty-tx","stepIndex":0,"role":"assistant","content":"hub fallback on empty transcript"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-cursor:0",
                r#"{"id":"m-cur","sessionId":"s-cursor","stepIndex":0,"role":"user","content":"cursor message from hub"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-opencode:0",
                r#"{"id":"m-oc","sessionId":"s-opencode","stepIndex":0,"role":"assistant","content":"opencode message from hub"}"#,
            );
        }

        let tx_dir = paths
            .antigravity_brain_dir
            .join("s-agy-tx")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&tx_dir).unwrap();
        std::fs::write(
            tx_dir.join("transcript.jsonl"),
            concat!(
                r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>hello from transcript</USER_REQUEST>"}"#,
                "\n",
                r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"transcript reply"}"#,
                "\n"
            ),
        )
        .unwrap();

        let empty_tx_dir = paths
            .antigravity_brain_dir
            .join("s-agy-empty-tx")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&empty_tx_dir).unwrap();
        std::fs::write(
            empty_tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"type":"GENERIC","content":"ignored"}"#,
        )
        .unwrap();

        let s_agy_tx = Session {
            id: "s-agy-tx".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let tx_msgs = load_session_messages(&paths, &s_agy_tx).unwrap();
        assert_eq!(tx_msgs.len(), 2);
        assert_eq!(tx_msgs[0].content, "hello from transcript");
        assert_eq!(tx_msgs[1].content, "transcript reply");

        let s_agy_fb = Session {
            id: "s-agy-fallback".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let fb_msgs = load_session_messages(&paths, &s_agy_fb).unwrap();
        assert_eq!(fb_msgs.len(), 1);
        assert_eq!(fb_msgs[0].content, "hub fallback message");

        let s_agy_empty = Session {
            id: "s-agy-empty-tx".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let empty_fb_msgs = load_session_messages(&paths, &s_agy_empty).unwrap();
        assert_eq!(empty_fb_msgs.len(), 1);
        assert_eq!(empty_fb_msgs[0].content, "hub fallback on empty transcript");

        let s_cursor = Session {
            id: "s-cursor".to_string(),
            agent_type: AgentType::Cursor,
            ..Default::default()
        };
        let cursor_msgs = load_session_messages(&paths, &s_cursor).unwrap();
        assert_eq!(cursor_msgs.len(), 1);
        assert_eq!(cursor_msgs[0].content, "cursor message from hub");

        let s_opencode = Session {
            id: "s-opencode".to_string(),
            agent_type: AgentType::OpenCode,
            ..Default::default()
        };
        let oc_msgs = load_session_messages(&paths, &s_opencode).unwrap();
        assert_eq!(oc_msgs.len(), 1);
        assert_eq!(oc_msgs[0].content, "opencode message from hub");
    }

    #[test]
    fn load_workspace_snapshot_handles_missing_both_databases_gracefully() {
        let home = TempHome::new("empty-home");
        let paths = WorkspacePaths::from_home(home.path());

        assert_eq!(
            paths.hub_db,
            home.path().join(".agent-manager").join("hub.db")
        );
        assert_eq!(
            paths.antigravity_summaries_db,
            home.path()
                .join(".gemini")
                .join("antigravity")
                .join("conversation_summaries.db")
        );
        assert_eq!(
            paths.antigravity_brain_dir,
            home.path()
                .join(".gemini")
                .join("antigravity")
                .join("brain")
        );

        let snapshot = load_workspace_snapshot(&paths, 1_796_816_000_000).unwrap();
        assert!(snapshot.sessions.is_empty());
        assert!(snapshot.projects.is_empty());
        assert!(snapshot.labels.is_empty());
        assert!(snapshot.groups.is_empty());
        assert_eq!(snapshot.warnings.len(), 2);
    }

    #[test]
    fn applies_remaining_overlays_fallbacks_dedupes_agy_and_sorts_deterministically() {
        let home = TempHome::new("overlays-and-dedupe");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(&conn, "hidden_project", "/ws/hidden-by-path", "true");
            insert_kv(&conn, "hidden_project", "hidden-base", "true");

            insert_kv(
                &conn,
                "session_label_def",
                "lbl-b",
                r#"{"id":"lbl-b","name":"Zeta","color":"blue"}"#,
            );
            insert_kv(
                &conn,
                "session_label_def",
                "lbl-a",
                r#"{"id":"lbl-a","name":"alpha","color":"green"}"#,
            );
            insert_kv(
                &conn,
                "session_group_def",
                "grp-2",
                r#"{"id":"grp-2","projectId":"inferred:my-repo","name":"Zeta Group"}"#,
            );
            insert_kv(
                &conn,
                "session_group_def",
                "grp-1",
                r#"{"id":"grp-1","projectId":"inferred:my-repo","name":"alpha group"}"#,
            );

            // Real Antigravity fallback session with empty projectName (derived from workspacePath).
            insert_kv(
                &conn,
                "session",
                "s-real",
                r#"{"id":"s-real","agentType":"antigravity","workspacePath":"/ws/my-repo/","projectName":"","title":"Deploy Fix","status":"idle","updatedAt":1796815800}"#,
            );
            insert_kv(&conn, "session_group", "s-real", r#"{"groupId":"grp-1"}"#);
            // agy-* placeholder matching s-real's (project_name, title) case-insensitively -> must be removed.
            insert_kv(
                &conn,
                "session",
                "agy-dup",
                r#"{"id":"agy-dup","agentType":"antigravity","workspacePath":"/ws/my-repo","projectName":"MY-REPO","title":"  deploy fix  ","status":"running","updatedAt":1796815800}"#,
            );
            // agy-* placeholder with distinct title -> must survive.
            insert_kv(
                &conn,
                "session",
                "agy-keep",
                r#"{"id":"agy-keep","agentType":"antigravity","workspacePath":"/ws/my-repo","projectName":"my-repo","title":"Separate Draft","status":"running","updatedAt":1796815800}"#,
            );
            // UTF-8 ID with empty title -> safe 8-char fallback, plus tie-break sorting and group/parent overlays.
            insert_kv(
                &conn,
                "session",
                "phở-1234567890",
                r#"{"id":"phở-1234567890","agentType":"opencode","workspacePath":"/ws/old","projectName":"Old","title":"   ","status":"idle","updatedAt":1796815800}"#,
            );
            insert_kv(
                &conn,
                "session_project",
                "phở-1234567890",
                r#"{"workspacePath":"/ws/Relocated/","projectName":""}"#,
            );
            insert_kv(
                &conn,
                "session_group",
                "phở-1234567890",
                r#"{"groupId":"grp-1"}"#,
            );
            insert_kv(
                &conn,
                "session_parent",
                "phở-1234567890",
                r#"{"parentSessionId":"s-real"}"#,
            );

            // Deleted parent and self-parent must not be applied.
            insert_kv(
                &conn,
                "session",
                "s-self-parent",
                r#"{"id":"s-self-parent","agentType":"codex","workspacePath":"/ws/my-repo","projectName":"my-repo","title":"Self","parentSessionId":"s-self-parent","updatedAt":1796815700}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-del-parent",
                r#"{"id":"s-del-parent","agentType":"codex","workspacePath":"/ws/my-repo","projectName":"my-repo","title":"DelParent","updatedAt":1796815600}"#,
            );
            insert_kv(
                &conn,
                "session_parent",
                "s-del-parent",
                r#"{"parentSessionId":"s-gone"}"#,
            );
            insert_kv(
                &conn,
                "deleted_session",
                "s-gone",
                r#"{"deletedAt":1796815500}"#,
            );

            // Hidden by full path and by workspace basename.
            insert_kv(
                &conn,
                "session",
                "s-hide-path",
                r#"{"id":"s-hide-path","agentType":"opencode","workspacePath":"/ws/Hidden-By-Path","projectName":"Friendly","updatedAt":1796815900}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-hide-base",
                r#"{"id":"s-hide-base","agentType":"opencode","workspacePath":"/tmp/hidden-base/","projectName":"Friendly","updatedAt":1796815900}"#,
            );
        }

        let snapshot = load_workspace_snapshot(&paths, now_ms).unwrap();
        // Missing conversation_summaries.db yields 1 non-fatal warning while keeping hub.db fallback.
        assert_eq!(snapshot.warnings.len(), 1);

        let ids: Vec<&str> = snapshot.sessions.iter().map(|s| s.id.as_str()).collect();
        // Equal updated_at_ms (1_796_815_800_000) tie-breaks ascending by id: "agy-keep" < "phở-1234567890" < "s-real".
        assert_eq!(
            ids,
            vec![
                "agy-keep",
                "phở-1234567890",
                "s-real",
                "s-self-parent",
                "s-del-parent",
            ]
        );

        let utf8_sess = &snapshot.sessions[1];
        assert_eq!(utf8_sess.title, "Session #phở-1234");
        assert_eq!(utf8_sess.workspace_path, "/ws/Relocated");
        assert_eq!(utf8_sess.project_name, "Relocated");
        assert!(utf8_sess.group_id.is_empty());
        assert_eq!(utf8_sess.parent_session_id, "s-real");

        assert_eq!(snapshot.sessions[2].project_name, "my-repo");
        assert_eq!(snapshot.sessions[2].group_id, "grp-1");
        assert!(snapshot.sessions[3].parent_session_id.is_empty());
        assert!(snapshot.sessions[4].parent_session_id.is_empty());

        let label_names: Vec<&str> = snapshot.labels.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(label_names, vec!["alpha", "Zeta"]);

        let group_names: Vec<&str> = snapshot.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(group_names, vec!["alpha group", "Zeta Group"]);

        let proj_names: Vec<&str> = snapshot.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(proj_names, vec!["my-repo", "Relocated"]);
    }

    #[test]
    fn handles_corrupt_summaries_backfills_multi_agent_and_skips_excluded_summary_rows() {
        let now_ms: i64 = 1_796_816_200_000;

        // Corrupt conversation_summaries.db must warn and fall back to hub.db without aborting.
        let corrupt_home = TempHome::new("corrupt-summaries");
        let corrupt_paths = WorkspacePaths::from_home(corrupt_home.path());
        {
            let conn = create_hub_db(&corrupt_paths.hub_db);
            insert_kv(
                &conn,
                "session",
                "s-agy-fb",
                r#"{"id":"s-agy-fb","agentType":"antigravity","workspacePath":"/ws/app","projectName":"app","title":"Fallback Agy","status":"idle","updatedAt":1796815800}"#,
            );
        }
        std::fs::create_dir_all(corrupt_paths.antigravity_summaries_db.parent().unwrap()).unwrap();
        std::fs::write(&corrupt_paths.antigravity_summaries_db, b"not a sqlite db").unwrap();

        let corrupt_snap = load_workspace_snapshot(&corrupt_paths, now_ms).unwrap();
        assert_eq!(corrupt_snap.warnings.len(), 1);
        assert_eq!(corrupt_snap.sessions.len(), 1);
        assert_eq!(corrupt_snap.sessions[0].id, "s-agy-fb");

        // Valid summaries with deleted/peer exclusions and multi-agent backfill.
        let merge_home = TempHome::new("summary-exclusions-and-backfill");
        let merge_paths = WorkspacePaths::from_home(merge_home.path());
        {
            let conn = create_hub_db(&merge_paths.hub_db);
            insert_kv(
                &conn,
                "session",
                "s-multi-sparse",
                r#"{"id":"s-multi-sparse","agentType":"antigravity","status":"running","updatedAt":0}"#,
            );
            insert_kv(
                &conn,
                "session_agent_meta",
                "s-multi-sparse",
                r#"{"peerSessions":["s-peer-sum"]}"#,
            );
            insert_kv(
                &conn,
                "deleted_session",
                "s-del-sum",
                r#"{"deletedAt":1796815000}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-cursor:0",
                r#"{"id":"m1","sessionId":"s-cursor","stepIndex":0,"role":"user","content":"from hub only"}"#,
            );
        }
        {
            let conn = create_summaries_db(&merge_paths.antigravity_summaries_db);
            for (id, title, uri, status, ts) in [
                (
                    "s-multi-sparse",
                    "Backfilled Multi Title",
                    r#"["file:///ws/backfilled"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    1_796_815_900_000_i64,
                ),
                (
                    "s-del-sum",
                    "Deleted In Summary",
                    r#"["file:///ws/backfilled"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    1_796_815_950_000_i64,
                ),
                (
                    "s-peer-sum",
                    "Peer In Summary",
                    r#"["file:///ws/backfilled"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    1_796_815_960_000_i64,
                ),
            ] {
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, 'p1', '', 0, 0, 0, ?5)",
                    (id, title, uri, status, ts),
                )
                .unwrap();
            }
        }

        let snap = load_workspace_snapshot(&merge_paths, now_ms).unwrap();
        assert!(snap.warnings.is_empty());
        assert_eq!(snap.sessions.len(), 1);
        let multi = &snap.sessions[0];
        assert_eq!(multi.id, "s-multi-sparse");
        assert_eq!(multi.status, SessionStatus::Running);
        assert_eq!(multi.title, "Backfilled Multi Title");
        assert_eq!(multi.workspace_path, "/ws/backfilled");
        assert_eq!(multi.project_name, "backfilled");
        assert_eq!(multi.updated_at_ms, 1_796_815_900_000);

        // Decoy transcript for a Cursor session must be ignored in favor of hub.db.
        let decoy_dir = merge_paths
            .antigravity_brain_dir
            .join("s-cursor")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&decoy_dir).unwrap();
        std::fs::write(
            decoy_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"type":"USER_INPUT","content":"decoy transcript"}"#,
        )
        .unwrap();

        let cursor_msgs = load_session_messages(
            &merge_paths,
            &Session {
                id: "s-cursor".to_string(),
                agent_type: AgentType::Cursor,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cursor_msgs.len(), 1);
        assert_eq!(cursor_msgs[0].content, "from hub only");

        let blank_msgs = load_session_messages(
            &merge_paths,
            &Session {
                id: "   ".to_string(),
                agent_type: AgentType::Antigravity,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(blank_msgs.is_empty());

        // Path-traversal session ID must not probe transcript files outside antigravity_brain_dir.
        let escaped_logs = merge_paths
            .antigravity_brain_dir
            .parent()
            .unwrap()
            .join("escaped")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&escaped_logs).unwrap();
        std::fs::write(
            escaped_logs.join("transcript.jsonl"),
            r#"{"step_index":1,"type":"USER_INPUT","content":"escaped secret"}"#,
        )
        .unwrap();
        let traversal_msgs = load_session_messages(
            &merge_paths,
            &Session {
                id: "../escaped".to_string(),
                agent_type: AgentType::Antigravity,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(traversal_msgs.is_empty());
    }

    #[test]
    fn load_session_messages_prepends_branch_snapshots_to_antigravity_transcript() {
        let home = TempHome::new("branched-agy-transcript");
        let paths = WorkspacePaths::from_home(home.path());

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "session_branch",
                "s-branched-agy",
                r#"{"snapshotMessages":[{"id":"b2","sessionId":"s-branched-agy","stepIndex":0,"role":"assistant","content":"parent answer","isBranchContext":false,"createdAt":"2026-12-09T11:29:00Z"},{"id":"b1","sessionId":"s-branched-agy","stepIndex":-1,"role":"user","content":"parent prompt","isBranchContext":false,"createdAt":"2026-12-09T11:28:00Z"}]}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-branched-agy:0",
                r#"{"id":"m-stale","sessionId":"s-branched-agy","stepIndex":0,"role":"user","content":"stale hub live message"}"#,
            );
        }

        let tx_dir = paths
            .antigravity_brain_dir
            .join("s-branched-agy")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&tx_dir).unwrap();
        std::fs::write(
            tx_dir.join("transcript.jsonl"),
            concat!(
                r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>child follow up</USER_REQUEST>"}"#,
                "\n",
                r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"child reply"}"#,
                "\n"
            ),
        )
        .unwrap();

        let sess = Session {
            id: "s-branched-agy".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let msgs = load_session_messages(&paths, &sess).unwrap();
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0].content, "parent prompt");
        assert!(msgs[0].is_branch_context);
        assert_eq!(msgs[1].content, "parent answer");
        assert!(msgs[1].is_branch_context);
        assert_eq!(msgs[2].content, "child follow up");
        assert!(!msgs[2].is_branch_context);
        assert_eq!(msgs[3].content, "child reply");
        assert!(!msgs[3].is_branch_context);

        // Missing hub.db must be ignored gracefully when transcript.jsonl exists.
        let no_hub_home = TempHome::new("branched-agy-no-hub");
        let no_hub_paths = WorkspacePaths::from_home(no_hub_home.path());
        let no_hub_tx_dir = no_hub_paths
            .antigravity_brain_dir
            .join("s-branched-agy")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&no_hub_tx_dir).unwrap();
        std::fs::write(
            no_hub_tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>only transcript</USER_REQUEST>"}"#,
        )
        .unwrap();
        let no_hub_msgs = load_session_messages(&no_hub_paths, &sess).unwrap();
        assert_eq!(no_hub_msgs.len(), 1);
        assert_eq!(no_hub_msgs[0].content, "only transcript");
        assert!(!no_hub_msgs[0].is_branch_context);
    }

    #[test]
    fn multi_agent_session_hydrates_meta_and_routes_messages_to_hub_db() {
        let home = TempHome::new("multi-agent-meta-routing");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "session",
                "s-multi-lead",
                r#"{"id":"s-multi-lead","agentType":"antigravity","workspacePath":"/ws/app","projectName":"app","title":"Multi Lead","status":"running","model":"old-model","updatedAt":1796815900}"#,
            );
            insert_kv(
                &conn,
                "session_agent_meta",
                "s-multi-lead",
                r#"{"activeAgent":"opencode","model":"fallback-model","modelByAgent":{"antigravity":"gemini-2.5-pro","opencode":"claude-sonnet-4"},"peerSessions":{"opencode":"s-peer-oc"}}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-fallback-model",
                r#"{"id":"s-fallback-model","agentType":"antigravity","workspacePath":"/ws/app","projectName":"app","title":"Fallback Model","status":"idle","updatedAt":1796815800}"#,
            );
            insert_kv(
                &conn,
                "session_agent_meta",
                "s-fallback-model",
                r#"{"activeAgent":"codex","model":"gpt-5-codex","modelByAgent":{"antigravity":"gemini-pro"},"peerSessions":{"codex":"s-peer-cx"}}"#,
            );
            insert_kv(
                &conn,
                "session_branch",
                "s-multi-lead",
                r#"{"snapshotMessages":[{"id":"b0","sessionId":"s-multi-lead","stepIndex":-1,"role":"user","content":"branch context","createdAt":"2026-12-09T11:28:00Z"}]}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-multi-lead:0",
                r#"{"id":"m0","sessionId":"s-multi-lead","stepIndex":0,"role":"user","content":"agy turn from hub","agentType":"antigravity"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-multi-lead:1",
                r#"{"id":"m1","sessionId":"s-multi-lead","stepIndex":1,"role":"assistant","content":"opencode peer turn from hub","agentType":"opencode"}"#,
            );
        }

        // Write a decoy transcript.jsonl on disk; multi-agent session must ignore it and use hub.db.
        let decoy_tx_dir = paths
            .antigravity_brain_dir
            .join("s-multi-lead")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&decoy_tx_dir).unwrap();
        std::fs::write(
            decoy_tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>decoy transcript</USER_REQUEST>"}"#,
        )
        .unwrap();

        let snapshot = load_workspace_snapshot(&paths, now_ms).unwrap();
        assert_eq!(snapshot.sessions.len(), 2);

        let lead = snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s-multi-lead")
            .unwrap();
        assert!(lead.is_multi_agent);
        assert_eq!(lead.agent_type, AgentType::OpenCode);
        assert_eq!(lead.model, "claude-sonnet-4");

        let fallback = snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s-fallback-model")
            .unwrap();
        assert!(fallback.is_multi_agent);
        assert_eq!(fallback.agent_type, AgentType::Codex);
        assert_eq!(fallback.model, "gpt-5-codex");

        let msgs = load_session_messages(&paths, lead).unwrap();
        let contents: Vec<&str> = msgs.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(
            contents,
            vec![
                "branch context",
                "agy turn from hub",
                "opencode peer turn from hub",
            ]
        );
        assert!(msgs[0].is_branch_context);

        // Even if a multi-agent session still has activeAgent == antigravity, is_multi_agent keeps it on hub.db.
        let mut agy_multi = lead.clone();
        agy_multi.agent_type = AgentType::Antigravity;
        let agy_multi_msgs = load_session_messages(&paths, &agy_multi).unwrap();
        assert_eq!(agy_multi_msgs.len(), 3);
    }

    #[test]
    fn corrupt_state_db_rows_emit_warnings_without_failing_snapshot() {
        let home = TempHome::new("corrupt-state-db");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "session",
                "s-ok",
                r#"{"id":"s-ok","agentType":"opencode","workspacePath":"/ws/app","projectName":"app","title":"Original Title","status":"idle","updatedAt":1796815800}"#,
            );
            insert_kv(
                &conn,
                "session_label_def",
                "lbl-valid",
                r#"{"id":"lbl-valid","name":"Valid","color":"blue"}"#,
            );
        }

        let store = crate::settings_store::SettingsStore::open(
            home.path().join(".agent-desk").join("state.db"),
        )
        .unwrap();
        store
            .set_kv("session_title", "s-ok", "{corrupt-title-json")
            .unwrap();
        store
            .set_kv("session_label_def", "lbl-bad", "{corrupt-label-json")
            .unwrap();

        let snapshot = load_workspace_snapshot_with_store(&paths, Some(&store), now_ms).unwrap();
        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.sessions[0].title, "Original Title");
        assert_eq!(snapshot.labels.len(), 1);
        assert_eq!(snapshot.labels[0].id, "lbl-valid");
        assert!(
            snapshot
                .warnings
                .iter()
                .any(|w| w.contains("session_title") && w.contains("s-ok")),
            "expected warning for corrupt session_title row, got: {:?}",
            snapshot.warnings
        );
        assert!(
            snapshot
                .warnings
                .iter()
                .any(|w| w.contains("session_label_def") && w.contains("lbl-bad")),
            "expected warning for corrupt session_label_def row, got: {:?}",
            snapshot.warnings
        );
    }

    #[test]
    fn workspace_snapshot_remaps_inferred_groups_normalizes_hierarchy_and_reads_branch_origins() {
        let home = TempHome::new("remap-groups-hierarchy-branch");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            // Managed project "Alpha" replaces "inferred:alpha".
            insert_kv(
                &conn,
                "project",
                "p-alpha",
                r#"{"id":"p-alpha","name":"Alpha","path":"/ws/alpha","nodeId":"n1","source":"local"}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-root",
                r#"{"id":"s-root","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Root","updatedAt":1796815900}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-mid",
                r#"{"id":"s-mid","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Mid","updatedAt":1796815850}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-grandchild",
                r#"{"id":"s-grandchild","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Grandchild","updatedAt":1796815800}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-cycle-a",
                r#"{"id":"s-cycle-a","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Cycle A","updatedAt":1796815700}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-cycle-b",
                r#"{"id":"s-cycle-b","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Cycle B","updatedAt":1796815650}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-hub-branch",
                r#"{"id":"s-hub-branch","agentType":"antigravity","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Hub Branch","updatedAt":1796815600}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-state-branch",
                r#"{"id":"s-state-branch","agentType":"antigravity","workspacePath":"/ws/alpha","projectName":"Alpha","title":"State Branch","updatedAt":1796815550}"#,
            );

            // Legacy 2-level hierarchy: s-grandchild -> s-mid -> s-root, plus cycle A <-> B.
            insert_kv(
                &conn,
                "session_parent",
                "s-mid",
                r#"{"parentSessionId":"s-root"}"#,
            );
            insert_kv(
                &conn,
                "session_parent",
                "s-grandchild",
                r#"{"parentSessionId":"s-mid"}"#,
            );
            insert_kv(
                &conn,
                "session_parent",
                "s-cycle-a",
                r#"{"parentSessionId":"s-cycle-b"}"#,
            );
            insert_kv(
                &conn,
                "session_parent",
                "s-cycle-b",
                r#"{"parentSessionId":"s-cycle-a"}"#,
            );

            // hub.db branch origin for s-hub-branch.
            insert_kv(
                &conn,
                "session_branch",
                "s-hub-branch",
                r#"{"origin":{"sourceSessionId":"s-root","sourceSessionTitle":"Root","sourceStepIndex":3,"snapshotCount":2,"createdAt":"2026-12-09T11:30:00Z"},"snapshotMessages":[{"id":"b0","sessionId":"s-hub-branch","stepIndex":-1,"role":"user","content":"hub snap"}]}"#,
            );
        }

        let store = SettingsStore::open(home.path().join(".agent-desk").join("state.db")).unwrap();

        // State group with projectId="inferred:alpha" must remap at read time to "p-alpha" without mutating state.db.
        store
            .set_kv(
                "session_group_def",
                "grp_inferred_alpha",
                r#"{"id":"grp_inferred_alpha","projectId":"inferred:alpha","name":"alpha group","createdAt":1000,"updatedAt":1000}"#,
            )
            .unwrap();
        // Another group on managed p-alpha for deterministic sorting check.
        store
            .set_kv(
                "session_group_def",
                "grp_zeta_alpha",
                r#"{"id":"grp_zeta_alpha","projectId":"p-alpha","name":"Zeta Group","createdAt":1001,"updatedAt":1001}"#,
            )
            .unwrap();
        // Group whose project has no sessions right now: must be hidden from snapshot.groups but preserved in state.db.
        store
            .set_kv(
                "session_group_def",
                "grp_orphan_proj",
                r#"{"id":"grp_orphan_proj","projectId":"inferred:ghost","name":"Ghost Group","createdAt":1002,"updatedAt":1002}"#,
            )
            .unwrap();
        store
            .set_kv(
                "session_group",
                "s-root",
                r#"{"groupId":"grp_inferred_alpha"}"#,
            )
            .unwrap();
        // Child session having a groupId must have groupId stripped by normalization.
        store
            .set_kv("session_group", "s-mid", r#"{"groupId":"grp_zeta_alpha"}"#)
            .unwrap();
        // State branch record with deliberately non-ChatMessage snapshotMessages proves read_state_overrides only parses origin!
        store
            .set_kv(
                "session_branch",
                "s-state-branch",
                r#"{"origin":{"sourceSessionId":"s-root","sourceSessionTitle":"Root","sourceStepIndex":5,"snapshotCount":4,"createdAt":1796815500000},"snapshotMessages":"not-parsed-on-snapshot-load"}"#,
            )
            .unwrap();

        let snapshot = load_workspace_snapshot_with_store(&paths, Some(&store), now_ms).unwrap();
        assert_eq!(snapshot.groups.len(), 2);
        assert_eq!(snapshot.groups[0].id, "grp_inferred_alpha");
        assert_eq!(snapshot.groups[0].project_id, "p-alpha");
        assert_eq!(snapshot.groups[0].name, "alpha group");
        assert_eq!(snapshot.groups[1].id, "grp_zeta_alpha");
        assert_eq!(snapshot.groups[1].project_id, "p-alpha");

        // Underlying state.db rows remained intact (not deleted or rewritten).
        let raw_inferred = store
            .get_kv("session_group_def", "grp_inferred_alpha")
            .unwrap()
            .unwrap();
        assert!(raw_inferred.contains("inferred:alpha"));
        assert!(
            store
                .get_kv("session_group_def", "grp_orphan_proj")
                .unwrap()
                .is_some()
        );

        let by_id: HashMap<&str, &Session> = snapshot
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();
        assert_eq!(by_id["s-root"].group_id, "grp_inferred_alpha");
        assert_eq!(by_id["s-mid"].parent_session_id, "s-root");
        assert!(by_id["s-mid"].group_id.is_empty());
        assert_eq!(by_id["s-grandchild"].parent_session_id, "s-root");
        assert!(by_id["s-cycle-a"].parent_session_id.is_empty());
        assert!(by_id["s-cycle-b"].parent_session_id.is_empty());

        let hub_origin = by_id["s-hub-branch"]
            .branch_origin
            .as_ref()
            .expect("hub branch_origin hydrated");
        assert_eq!(hub_origin.source_session_id, "s-root");
        assert_eq!(hub_origin.source_step_index, 3);
        assert_eq!(hub_origin.snapshot_count, 2);

        let state_origin = by_id["s-state-branch"]
            .branch_origin
            .as_ref()
            .expect("state branch_origin hydrated");
        assert_eq!(state_origin.source_session_id, "s-root");
        assert_eq!(state_origin.source_step_index, 5);
        assert_eq!(state_origin.snapshot_count, 4);

        // Verify re-exported normalize_session_hierarchy_and_groups clears group on project mismatch too.
        let mut manual_sessions = vec![Session {
            id: "s-mismatch".to_string(),
            workspace_path: "/ws/other".to_string(),
            project_name: "Other".to_string(),
            group_id: "grp_inferred_alpha".to_string(),
            ..Session::default()
        }];
        normalize_session_hierarchy_and_groups(
            &mut manual_sessions,
            &snapshot.groups,
            &snapshot.projects,
        );
        assert!(manual_sessions[0].group_id.is_empty());
    }

    #[test]
    fn load_session_messages_with_store_returns_state_branch_snapshots_before_and_after_transcript()
    {
        let home = TempHome::new("state-branch-messages");
        let paths = WorkspacePaths::from_home(home.path());
        let store = SettingsStore::open(home.path().join(".agent-desk").join("state.db")).unwrap();

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "session_branch",
                "s-hub-only-branch",
                r#"{"origin":{"sourceSessionId":"s-src","sourceSessionTitle":"Src","sourceStepIndex":0,"snapshotCount":1,"createdAt":1796815000000},"snapshotMessages":[{"id":"hb0","sessionId":"s-hub-only-branch","stepIndex":-1,"role":"user","content":"from hub snapshot"}]}"#,
            );
        }

        let origin = crate::models::SessionBranchOrigin {
            source_session_id: "s-src".to_string(),
            source_session_title: "Source".to_string(),
            source_step_index: 1,
            snapshot_count: 0,
            created_at_ms: 1_796_816_000_000,
        };
        let snaps = vec![
            ChatMessage {
                id: "orig-0".to_string(),
                session_id: "s-src".to_string(),
                step_index: 0,
                role: "user".to_string(),
                content: "prior prompt".to_string(),
                ..Default::default()
            },
            ChatMessage {
                id: "orig-1".to_string(),
                session_id: "s-src".to_string(),
                step_index: 1,
                role: "assistant".to_string(),
                content: "prior reply".to_string(),
                ..Default::default()
            },
        ];
        crate::metadata::save_session_branch_and_parent(
            &store,
            "s-state-branch",
            "s-src",
            origin,
            &snaps,
            1_796_816_000_000,
        )
        .unwrap();

        let state_sess = Session {
            id: "s-state-branch".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };

        // 1. Before transcript.jsonl exists on disk: still returns snapshotMessages immediately.
        let before_tx =
            load_session_messages_with_store(&paths, &state_sess, Some(&store)).unwrap();
        assert_eq!(before_tx.len(), 2);
        assert!(
            before_tx
                .iter()
                .all(|m| m.is_branch_context && m.step_index < 0)
        );
        assert_eq!(before_tx[0].content, "prior prompt");
        assert_eq!(before_tx[1].content, "prior reply");

        // 2. Empty transcript.jsonl (no user/model turns yet): still returns snapshotMessages.
        let tx_dir = paths
            .antigravity_brain_dir
            .join("s-state-branch")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&tx_dir).unwrap();
        std::fs::write(
            tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"type":"GENERIC","content":"ignored"}"#,
        )
        .unwrap();
        let empty_tx = load_session_messages_with_store(&paths, &state_sess, Some(&store)).unwrap();
        assert_eq!(empty_tx.len(), 2);
        assert!(empty_tx.iter().all(|m| m.is_branch_context));

        // 3. After transcript.jsonl has live turns: returns [snapshotMessages..., tx_msgs...].
        std::fs::write(
            tx_dir.join("transcript.jsonl"),
            concat!(
                r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>branch prompt</USER_REQUEST>"}"#,
                "\n",
                r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"branch reply"}"#,
                "\n"
            ),
        )
        .unwrap();
        let after_tx = load_session_messages_with_store(&paths, &state_sess, Some(&store)).unwrap();
        assert_eq!(after_tx.len(), 4);
        assert!(after_tx[0].is_branch_context);
        assert!(after_tx[1].is_branch_context);
        assert_eq!(after_tx[2].content, "branch prompt");
        assert!(!after_tx[2].is_branch_context);
        assert_eq!(after_tx[3].content, "branch reply");
        assert!(!after_tx[3].is_branch_context);

        // 4. Fallback to hub.db when not present in state.db.
        let hub_sess = Session {
            id: "s-hub-only-branch".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let hub_msgs = load_session_messages_with_store(&paths, &hub_sess, Some(&store)).unwrap();
        assert_eq!(hub_msgs.len(), 1);
        assert_eq!(hub_msgs[0].content, "from hub snapshot");
        assert!(hub_msgs[0].is_branch_context);

        // load_session_messages delegates cleanly with store = None.
        let via_legacy = load_session_messages(&paths, &hub_sess).unwrap();
        assert_eq!(via_legacy, hub_msgs);
    }

    #[test]
    fn load_session_messages_with_store_rehydrates_message_attachment_bindings() {
        use crate::attachments::{self, MessageAttachmentBinding};
        use crate::models::{AgentType, PromptAttachment};

        let home = TempHome::new("msg-attachment-rehydrate");
        let paths = WorkspacePaths::from_home(home.path());
        let store = SettingsStore::open(home.path().join(".agent-desk").join("state.db")).unwrap();

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "message",
                "s-att:0",
                r#"{"id":"m0","sessionId":"s-att","stepIndex":0,"role":"user","content":"dup prompt"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-att:1",
                r#"{"id":"m1","sessionId":"s-att","stepIndex":1,"role":"assistant","content":"reply"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-att:2",
                "{\"id\":\"m2\",\"sessionId\":\"s-att\",\"stepIndex\":2,\"role\":\"user\",\"content\":\"dup prompt\\n\\nAttached workspace file(s):\\n- src/main.rs\"}",
            );
        }

        // Binding lives only in state.db; baseline skips the first identical prompt.
        attachments::record_message_attachment_binding(
            &store,
            MessageAttachmentBinding {
                id: "mb-1".to_string(),
                session_id: "s-att".to_string(),
                clean_content: "dup prompt".to_string(),
                dispatched_content: "dup prompt\n\nAttached workspace file(s):\n- src/main.rs"
                    .to_string(),
                normalized_match_keys: Vec::new(),
                baseline_user_count: 1,
                attachments: vec![PromptAttachment {
                    id: "att-1".to_string(),
                    kind: attachments::ATTACHMENT_KIND_UPLOAD.to_string(),
                    name: "spec.png".to_string(),
                    mime_type: "image/png".to_string(),
                    size_bytes: 12,
                    is_image: true,
                    ..Default::default()
                }],
                created_at_ms: 1_800_000_000_000,
            },
        )
        .unwrap();

        let sess = Session {
            id: "s-att".to_string(),
            agent_type: AgentType::OpenCode,
            ..Default::default()
        };
        let msgs = load_session_messages_with_store(&paths, &sess, Some(&store)).unwrap();
        assert_eq!(msgs.len(), 3);
        assert!(msgs[0].attachments.is_empty());
        assert_eq!(msgs[0].content, "dup prompt");
        assert!(msgs[1].attachments.is_empty());
        assert_eq!(msgs[2].attachments.len(), 1);
        assert_eq!(msgs[2].attachments[0].id, "att-1");
        // Dispatched workspace-refs suffix restored to the clean prompt.
        assert_eq!(msgs[2].content, "dup prompt");

        // Without a store, hub.db has no binding -> no rehydration.
        let msgs_no_store = load_session_messages_with_store(&paths, &sess, None).unwrap();
        assert!(msgs_no_store.iter().all(|m| m.attachments.is_empty()));
    }

    #[test]
    fn snapshot_with_meta_enriches_active_subagents_caps_idle_at_10_and_isolates_orphans() {
        let home = TempHome::new("subagent-snapshot-meta");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(&conn, "hidden_project", "secret-repo", "true");
            insert_kv(
                &conn,
                "deleted_session",
                "root-del",
                r#"{"deletedAt":1796815000}"#,
            );
        }

        {
            let conn = create_summaries_db(&paths.antigravity_summaries_db);
            // Root waiting on subagents (CASCADE_RUN_STATUS_IDLE + not_fully_idle = 1).
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, 'p1', '', 0, ?5, 0, ?6)",
                (
                    "root-wait",
                    "Root Waiting",
                    r#"["file:///ws/repo"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    1_i64,
                    now_ms - 10_000,
                ),
            )
            .unwrap();
            // Root running directly (CASCADE_RUN_STATUS_RUNNING).
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, 'p1', '', 0, ?5, 0, ?6)",
                (
                    "root-run",
                    "Root Running",
                    r#"["file:///ws/repo"]"#,
                    "CASCADE_RUN_STATUS_RUNNING",
                    0_i64,
                    now_ms - 20_000,
                ),
            )
            .unwrap();
            // Deleted & hidden roots.
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 0, 0, ?4)",
                ("root-del", "Deleted", r#"["file:///ws/repo"]"#, now_ms - 30_000),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 0, 0, ?4)",
                ("root-hidden", "Hidden", r#"["file:///ws/secret-repo"]"#, now_ms - 30_000),
            )
            .unwrap();

            // 1 active running subagent under root-wait (nested depth 2 via intermediate idle parent).
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', ?3, 2, 0, 0, ?4)",
                (
                    "11111111-1111-1111-1111-111111111111",
                    "Nested Runner",
                    "sub-idle-01",
                    now_ms - 1_000,
                ),
            )
            .unwrap();
            // 12 idle subagents under root-wait. sub-idle-01 has not_fully_idle=0 so stays Idle; others are plain Idle.
            for idx in 1..=12_i64 {
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, '[]', 'CASCADE_RUN_STATUS_IDLE', 'p1', 'root-wait', 1, 0, 0, ?3)",
                    (
                        format!("sub-idle-{idx:02}"),
                        format!("Idle {idx:02}"),
                        now_ms - (idx * 10_000),
                    ),
                )
                .unwrap();
            }
            // Orphan subagents under deleted/hidden roots must be ignored.
            conn.execute(
                "INSERT INTO conversation_summaries VALUES ('sub-orphan-del', 'Orphan Del', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'root-del', 1, 0, 0, ?1)",
                [now_ms - 500],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES ('sub-orphan-hid', 'Orphan Hid', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'root-hidden', 1, 0, 0, ?1)",
                [now_ms - 500],
            )
            .unwrap();
        }

        // Parent hint for 11111111-1111-1111-1111-111111111111.
        let parent_tx_dir = paths
            .antigravity_brain_dir
            .join("root-wait")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&parent_tx_dir).unwrap();
        std::fs::write(
            parent_tx_dir.join("transcript.jsonl"),
            [
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Spawn","tool_calls":[{"name":"invoke_subagent","args":{"Role":"Active Researcher","TypeName":"research"}}]}"#,
                r#"{"step_index":2,"source":"MODEL","type":"GENERIC","content":"{\"conversationId\":\"11111111-1111-1111-1111-111111111111\"}"}"#,
            ]
            .join("\n"),
        )
        .unwrap();

        // Active subagent transcript (must be read).
        let active_tx_dir = paths
            .antigravity_brain_dir
            .join("11111111-1111-1111-1111-111111111111")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&active_tx_dir).unwrap();
        std::fs::write(
            active_tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Đang rà soát API","tool_calls":[{"name":"read_file","args":{"Path":"/repo/src/lib.rs"}}]}"#,
        )
        .unwrap();

        // Idle subagent decoy transcript (must NOT be read during snapshot load).
        let idle_tx_dir = paths
            .antigravity_brain_dir
            .join("sub-idle-01")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&idle_tx_dir).unwrap();
        std::fs::write(
            idle_tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"DECOY SUMMARY SHOULD NOT BE READ","tool_calls":[{"name":"run_command","args":{"CommandLine":"echo decoy"}}]}"#,
        )
        .unwrap();

        let meta = load_workspace_snapshot_with_meta(&paths, None, now_ms).unwrap();
        assert_eq!(
            meta.base_statuses.get("root-wait").copied(),
            Some(SessionStatus::Idle)
        );
        assert!(meta.waiting_subagents_hints.contains("root-wait"));
        assert_eq!(
            meta.base_statuses.get("root-run").copied(),
            Some(SessionStatus::Running)
        );
        assert!(!meta.waiting_subagents_hints.contains("root-run"));

        let sessions_by_id: HashMap<&str, &Session> = meta
            .snapshot
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();
        assert!(!sessions_by_id.contains_key("root-del"));
        assert!(!sessions_by_id.contains_key("root-hidden"));
        assert!(!sessions_by_id.contains_key("sub-orphan-del"));
        assert!(!sessions_by_id.contains_key("sub-orphan-hid"));

        let root_wait = sessions_by_id["root-wait"];
        assert_eq!(root_wait.status, SessionStatus::Running);
        assert!(root_wait.waiting_subagents);
        assert_eq!(root_wait.subagents.len(), 11);
        assert_eq!(
            root_wait.subagents[0].id,
            "11111111-1111-1111-1111-111111111111"
        );
        assert_eq!(root_wait.subagents[0].name, "Active Researcher");
        assert_eq!(root_wait.subagents[0].role, "research");
        assert_eq!(root_wait.subagents[0].status, SessionStatus::Running);
        assert_eq!(root_wait.subagents[0].activity, "read_file: lib.rs");
        assert_eq!(root_wait.subagents[0].summary, "Đang rà soát API");
        assert_eq!(root_wait.activity, "Active Researcher: read_file: lib.rs");
        assert_eq!(root_wait.subagents[1].id, "sub-idle-01");
        assert!(root_wait.subagents[1].activity.is_empty());
        assert_ne!(
            root_wait.subagents[1].summary,
            "DECOY SUMMARY SHOULD NOT BE READ"
        );
        assert!(!root_wait.subagents.iter().any(|s| s.id == "sub-idle-11"));
        assert!(!root_wait.subagents.iter().any(|s| s.id == "sub-idle-12"));

        // Direct sort_and_cap_subagents check with 12 idle + 1 running + 1 waiting -> 10 idle + 2 active.
        let mut mixed = Vec::new();
        for idx in 1..=12_i64 {
            mixed.push(crate::models::SubagentInfo {
                id: format!("idle-{idx:02}"),
                parent_id: "root".to_string(),
                name: format!("Idle {idx}"),
                status: SessionStatus::Idle,
                updated_at_ms: 1_000 + idx,
                ..Default::default()
            });
        }
        mixed.push(crate::models::SubagentInfo {
            id: "run-1".to_string(),
            parent_id: "root".to_string(),
            name: "Runner".to_string(),
            status: SessionStatus::Running,
            updated_at_ms: 500,
            ..Default::default()
        });
        mixed.push(crate::models::SubagentInfo {
            id: "wait-1".to_string(),
            parent_id: "root".to_string(),
            name: "Waiter".to_string(),
            status: SessionStatus::WaitingPermission,
            has_pending_permission: true,
            updated_at_ms: 400,
            ..Default::default()
        });
        sort_and_cap_subagents(&mut mixed);
        assert_eq!(mixed.len(), 12);
        assert_eq!(mixed[0].id, "wait-1");
        assert_eq!(mixed[1].id, "run-1");
        assert_eq!(mixed[2].id, "idle-12");
        assert_eq!(mixed[11].id, "idle-03");
    }

    #[test]
    fn snapshot_with_meta_propagates_running_from_older_child_to_newer_not_fully_idle_ancestors() {
        let home = TempHome::new("subagent-reverse-order-propagation");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;
        let stale_window = crate::antigravity::STALE_NOT_FULLY_IDLE_WINDOW_MS;

        {
            let conn = create_summaries_db(&paths.antigravity_summaries_db);
            // Root itself is IDLE with not_fully_idle=0 (status depends strictly on rolled-up subagents).
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 0, 0, ?4)",
                (
                    "root-nested",
                    "Root Nested",
                    r#"["file:///ws/repo"]"#,
                    now_ms - 5_000,
                ),
            )
            .unwrap();
            // Stale-timestamp (>= 10 min) intermediate parents with not_fully_idle=1 ordered BEFORE the older Running leaf child.
            conn.execute(
                "INSERT INTO conversation_summaries VALUES ('mid-1', 'Mid 1', '[]', 'CASCADE_RUN_STATUS_IDLE', 'p1', 'root-nested', 1, 1, 0, ?1)",
                [now_ms - stale_window - 1_000],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES ('mid-2', 'Mid 2', '[]', 'CASCADE_RUN_STATUS_IDLE', 'p1', 'mid-1', 2, 1, 0, ?1)",
                [now_ms - stale_window - 2_000],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES ('leaf-3', 'Leaf 3', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'mid-2', 3, 0, 0, ?1)",
                [now_ms - stale_window - 5_000],
            )
            .unwrap();
        }

        let meta = load_workspace_snapshot_with_meta(&paths, None, now_ms).unwrap();
        assert_eq!(
            meta.base_statuses.get("root-nested").copied(),
            Some(SessionStatus::Idle)
        );
        let root = meta
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "root-nested")
            .expect("root-nested session present");
        assert_eq!(root.status, SessionStatus::Running);
        assert!(root.waiting_subagents);

        let subs_by_id: HashMap<&str, &crate::models::SubagentInfo> =
            root.subagents.iter().map(|s| (s.id.as_str(), s)).collect();
        assert_eq!(subs_by_id["leaf-3"].status, SessionStatus::Running);
        assert_eq!(subs_by_id["mid-2"].status, SessionStatus::Running);
        assert_eq!(subs_by_id["mid-1"].status, SessionStatus::Running);
    }

    #[test]
    fn snapshot_with_meta_propagates_running_across_depth_10_reverse_order_chain() {
        let home = TempHome::new("subagent-depth10-reverse-propagation");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;
        let stale_window = crate::antigravity::STALE_NOT_FULLY_IDLE_WINDOW_MS;

        {
            let conn = create_summaries_db(&paths.antigravity_summaries_db);
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 0, 0, ?4)",
                (
                    "root-deep10",
                    "Root Depth 10",
                    r#"["file:///ws/repo"]"#,
                    now_ms - 100,
                ),
            )
            .unwrap();
            // 9 intermediate hops (mid-1 .. mid-9) ordered newest-first before older Running leaf-10 at depth 10.
            for hop in 1..=9_i64 {
                let id = format!("mid-{hop}");
                let parent = if hop == 1 {
                    "root-deep10".to_string()
                } else {
                    format!("mid-{}", hop - 1)
                };
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, '[]', 'CASCADE_RUN_STATUS_IDLE', 'p1', ?3, ?4, 1, 0, ?5)",
                    (
                        id,
                        format!("Mid {hop}"),
                        parent,
                        hop,
                        now_ms - stale_window - (hop * 1_000),
                    ),
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO conversation_summaries VALUES ('leaf-10', 'Leaf 10', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'mid-9', 10, 0, 0, ?1)",
                [now_ms - stale_window - 10_000],
            )
            .unwrap();
        }

        let meta = load_workspace_snapshot_with_meta(&paths, None, now_ms).unwrap();
        let root = meta
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "root-deep10")
            .expect("root-deep10 session present");
        assert_eq!(root.status, SessionStatus::Running);
        assert!(root.waiting_subagents);
        assert_eq!(root.subagents.len(), 10);

        let subs_by_id: HashMap<&str, &crate::models::SubagentInfo> =
            root.subagents.iter().map(|s| (s.id.as_str(), s)).collect();
        assert_eq!(subs_by_id["leaf-10"].status, SessionStatus::Running);
        for hop in 1..=9 {
            let id = format!("mid-{hop}");
            assert_eq!(
                subs_by_id[id.as_str()].status,
                SessionStatus::Running,
                "expected {id} to be promoted to Running"
            );
        }
    }

    #[test]
    fn attach_discovered_subagents_anchors_steps_inherits_nested_and_guards_multi_agent() {
        let home = TempHome::new("subagent-anchoring-nested-multi");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        let root_single = "00000000-0000-0000-0000-000000000001";
        let sub_a = "11111111-1111-1111-1111-111111111111";
        let sub_b = "22222222-2222-2222-2222-222222222222";
        let sub_nested = "33333333-3333-3333-3333-333333333333";
        let root_multi = "00000000-0000-0000-0000-000000000002";
        let sub_multi = "44444444-4444-4444-4444-444444444444";

        {
            let conn = create_summaries_db(&paths.antigravity_summaries_db);
            for (id, title, ws, parent, depth, ts) in [
                (
                    root_single,
                    "Root Single",
                    r#"["file:///ws/repo"]"#,
                    "",
                    0_i64,
                    now_ms - 1_000,
                ),
                (sub_a, "Raw Sub A", "[]", root_single, 1_i64, now_ms - 2_000),
                (sub_b, "Raw Sub B", "[]", root_single, 1_i64, now_ms - 3_000),
                (sub_nested, "Raw Nested", "[]", sub_a, 2_i64, now_ms - 4_000),
                (
                    root_multi,
                    "Root Multi",
                    r#"["file:///ws/repo"]"#,
                    "",
                    0_i64,
                    now_ms - 1_500,
                ),
                (
                    sub_multi,
                    "Raw Multi Sub",
                    "[]",
                    root_multi,
                    1_i64,
                    now_ms - 2_500,
                ),
            ] {
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, 'CASCADE_RUN_STATUS_IDLE', 'p1', ?4, ?5, 0, 0, ?6)",
                    (id, title, ws, parent, depth, ts),
                )
                .unwrap();
            }
        }

        {
            let hub = create_hub_db(&paths.hub_db);
            insert_kv(
                &hub,
                "session_agent_meta",
                root_multi,
                r#"{"activeAgent":"antigravity","peerSessions":{"codex":"peer-cx-1"}}"#,
            );
        }

        let single_tx = subagent_transcript_path(&paths, root_single).unwrap();
        std::fs::create_dir_all(single_tx.parent().unwrap()).unwrap();
        std::fs::write(
            &single_tx,
            [
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>Audit</USER_REQUEST>"}"#,
                r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Launching two","tool_calls":[{"name":"invoke_subagent","args":{"Role":"Researcher","TypeName":"research"}},{"name":"invoke_subagent","args":{"Role":"Tester","TypeName":"test"}}]}"#,
                &format!(
                    r#"{{"step_index":4,"source":"MODEL","type":"GENERIC","content":"{{\"conversationId\":\"{sub_a}\"}}"}}"#
                ),
                &format!(
                    r#"{{"step_index":5,"source":"MODEL","type":"GENERIC","content":"{{\"conversationId\":\"{sub_b}\"}}"}}"#
                ),
            ]
            .join("\n"),
        )
        .unwrap();

        let multi_tx = subagent_transcript_path(&paths, root_multi).unwrap();
        std::fs::create_dir_all(multi_tx.parent().unwrap()).unwrap();
        std::fs::write(
            &multi_tx,
            [
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>Multi</USER_REQUEST>"}"#,
                r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Launching multi sub","tool_calls":[{"name":"invoke_subagent","args":{"Role":"Multi Sub","TypeName":"research"}}]}"#,
                &format!(
                    r#"{{"step_index":6,"source":"MODEL","type":"GENERIC","content":"{{\"conversationId\":\"{sub_multi}\"}}"}}"#
                ),
            ]
            .join("\n"),
        )
        .unwrap();

        let snapshot = load_workspace_snapshot(&paths, now_ms).unwrap();

        let single = snapshot
            .sessions
            .iter()
            .find(|s| s.id == root_single)
            .expect("root-single present");
        assert!(!single.is_multi_agent);
        let single_subs: HashMap<&str, &crate::models::SubagentInfo> = single
            .subagents
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();
        assert_eq!(single_subs[sub_a].name, "Researcher");
        assert_eq!(single_subs[sub_a].parent_step_index, Some(3));
        assert_eq!(single_subs[sub_a].spawn_order, 0);

        assert_eq!(single_subs[sub_b].name, "Tester");
        assert_eq!(single_subs[sub_b].parent_step_index, Some(3));
        assert_eq!(single_subs[sub_b].spawn_order, 1);

        assert_eq!(single_subs[sub_nested].parent_step_index, Some(3));
        assert_eq!(single_subs[sub_nested].spawn_order, 1002);

        let multi = snapshot
            .sessions
            .iter()
            .find(|s| s.id == root_multi)
            .expect("root-multi present");
        assert!(multi.is_multi_agent);
        let multi_subs: HashMap<&str, &crate::models::SubagentInfo> =
            multi.subagents.iter().map(|s| (s.id.as_str(), s)).collect();
        assert_eq!(multi_subs[sub_multi].name, "Multi Sub");
        assert_eq!(multi_subs[sub_multi].parent_step_index, None);
        assert_eq!(multi_subs[sub_multi].spawn_order, 0);
    }

    #[test]
    fn resolve_anchored_subagent_hint_handles_cycles_depth_and_case() {
        let mut hints = HashMap::new();
        hints.insert(
            "11111111-1111-1111-1111-111111111111".to_string(),
            SubagentHint {
                name: "Researcher".to_string(),
                role: "research".to_string(),
                step_index: 3,
                spawn_order: 2,
            },
        );

        let mut parent_links = HashMap::new();
        parent_links.insert("cyc-a".to_string(), "cyc-b".to_string());
        parent_links.insert("cyc-b".to_string(), "cyc-a".to_string());

        // Uppercase direct match returns is_inherited = false.
        let direct = resolve_anchored_subagent_hint(
            "11111111-1111-1111-1111-111111111111"
                .to_ascii_uppercase()
                .as_str(),
            &parent_links,
            &hints,
        );
        assert_eq!(
            direct.map(|(h, inh)| (h.step_index, h.spawn_order, inh)),
            Some((3, 2, false))
        );

        // Cycle terminates cleanly without infinite loop.
        assert_eq!(
            resolve_anchored_subagent_hint("cyc-a", &parent_links, &hints),
            None
        );

        // Chain at MAX_SUBAGENT_LINEAGE_DEPTH (10) hops resolves; 11 hops returns None.
        let mut chain_links = HashMap::new();
        for hop in 1..=11_usize {
            let child = format!("hop-{hop}");
            let parent = if hop == 1 {
                "11111111-1111-1111-1111-111111111111".to_string()
            } else {
                format!("hop-{}", hop - 1)
            };
            chain_links.insert(child, parent);
        }
        assert_eq!(
            resolve_anchored_subagent_hint("hop-10", &chain_links, &hints)
                .map(|(h, inh)| (h.step_index, inh)),
            Some((3, true))
        );
        assert_eq!(
            resolve_anchored_subagent_hint("hop-11", &chain_links, &hints),
            None
        );
    }

    #[test]
    fn apply_live_subagent_overlay_demotes_parent_when_last_subagent_stopped_within_8s() {
        let now_ms: i64 = 1_796_816_200_000;
        let sub_running = crate::models::SubagentInfo {
            id: "sub-1".to_string(),
            parent_id: "root-wait".to_string(),
            name: "Researcher".to_string(),
            status: SessionStatus::Running,
            activity: "Đang đọc file".to_string(),
            summary: "Đang phân tích".to_string(),
            updated_at_ms: now_ms - 1_000,
            ..Default::default()
        };

        let mut stopped = HashMap::new();
        stopped.insert("sub-1".to_string(), now_ms - 3_000);

        // Parent with base_status=Idle + waiting hint demotes cleanly to Idle when sub-1 stopped within 8s.
        let mut parent_wait = Session {
            id: "root-wait".to_string(),
            status: SessionStatus::Running,
            waiting_subagents: true,
            subagents: vec![sub_running.clone()],
            ..Default::default()
        };
        apply_live_subagent_overlay(
            &mut parent_wait,
            SessionStatus::Idle,
            true,
            &[],
            &stopped,
            now_ms,
        );
        assert_eq!(parent_wait.status, SessionStatus::Idle);
        assert!(!parent_wait.waiting_subagents);
        assert_eq!(parent_wait.subagents[0].status, SessionStatus::Idle);
        assert!(!parent_wait.subagents[0].has_pending_permission);
        assert_eq!(parent_wait.subagents[0].summary, "Đã dừng bởi người dùng");
        assert!(parent_wait.subagents[0].activity.is_empty());

        // Parent with base_status=Running keeps Running even after its last subagent stopped.
        let mut parent_run = Session {
            id: "root-run".to_string(),
            status: SessionStatus::Running,
            waiting_subagents: true,
            subagents: vec![crate::models::SubagentInfo {
                parent_id: "root-run".to_string(),
                ..sub_running
            }],
            ..Default::default()
        };
        apply_live_subagent_overlay(
            &mut parent_run,
            SessionStatus::Running,
            false,
            &[],
            &stopped,
            now_ms,
        );
        assert_eq!(parent_run.status, SessionStatus::Running);
        assert!(!parent_run.waiting_subagents);
        assert_eq!(parent_run.subagents[0].status, SessionStatus::Idle);

        // Pending permission belonging to an un-flushed subagent synthesizes SubagentInfo & elevates parent.
        let perm = crate::acp::PendingPermissionInfo {
            id: "perm-sub".to_string(),
            session_id: "sub-perm".to_string(),
            tool_name: "run_command".to_string(),
            summary: "cargo test".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: now_ms - 200,
            questions: Vec::new(),
            parent_session_id: Some("root-wait".to_string()),
            subagent_name: Some("Tester".to_string()),
        };
        let mut parent_perm = Session {
            id: "root-wait".to_string(),
            status: SessionStatus::Idle,
            ..Default::default()
        };
        apply_live_subagent_overlay(
            &mut parent_perm,
            SessionStatus::Idle,
            false,
            &[&perm],
            &HashMap::new(),
            now_ms,
        );
        assert_eq!(parent_perm.status, SessionStatus::WaitingPermission);
        assert!(parent_perm.waiting_subagents);
        assert_eq!(parent_perm.subagents.len(), 1);
        assert_eq!(parent_perm.subagents[0].id, "sub-perm");
        assert_eq!(parent_perm.subagents[0].name, "Tester");
        assert_eq!(
            parent_perm.subagents[0].status,
            SessionStatus::WaitingPermission
        );
        assert!(parent_perm.subagents[0].has_pending_permission);
        assert_eq!(parent_perm.subagents[0].parent_step_index, None);
        assert_eq!(parent_perm.subagents[0].spawn_order, 0);

        // Stopping sub-1 clears parent's stale activity from sub-1 so active sibling sub-2 activity surfaces.
        let sub_sibling = crate::models::SubagentInfo {
            id: "sub-2".to_string(),
            parent_id: "root-siblings".to_string(),
            name: "Tester".to_string(),
            status: SessionStatus::Running,
            activity: "Đang chạy cargo test".to_string(),
            updated_at_ms: now_ms - 500,
            ..Default::default()
        };
        let mut parent_with_sibling = Session {
            id: "root-siblings".to_string(),
            status: SessionStatus::Running,
            waiting_subagents: true,
            activity: "Researcher: Đang đọc file".to_string(),
            subagents: vec![
                crate::models::SubagentInfo {
                    id: "sub-1".to_string(),
                    parent_id: "root-siblings".to_string(),
                    name: "Researcher".to_string(),
                    status: SessionStatus::Running,
                    activity: "Đang đọc file".to_string(),
                    updated_at_ms: now_ms - 1_000,
                    ..Default::default()
                },
                sub_sibling,
            ],
            ..Default::default()
        };
        apply_live_subagent_overlay(
            &mut parent_with_sibling,
            SessionStatus::Idle,
            false,
            &[],
            &stopped,
            now_ms,
        );
        assert_eq!(parent_with_sibling.status, SessionStatus::Running);
        assert!(parent_with_sibling.waiting_subagents);
        assert_eq!(parent_with_sibling.activity, "Tester: Đang chạy cargo test");

        // Parent's own unrelated activity is preserved when sub-1 is stopped.
        let mut parent_own_activity = Session {
            id: "root-own".to_string(),
            status: SessionStatus::Running,
            activity: "Đang sửa composer".to_string(),
            subagents: vec![crate::models::SubagentInfo {
                id: "sub-1".to_string(),
                parent_id: "root-own".to_string(),
                name: "Researcher".to_string(),
                status: SessionStatus::Running,
                activity: "Đang đọc file".to_string(),
                updated_at_ms: now_ms - 1_000,
                ..Default::default()
            }],
            ..Default::default()
        };
        apply_live_subagent_overlay(
            &mut parent_own_activity,
            SessionStatus::Running,
            false,
            &[],
            &stopped,
            now_ms,
        );
        assert_eq!(parent_own_activity.status, SessionStatus::Running);
        assert_eq!(parent_own_activity.activity, "Đang sửa composer");
    }

    #[test]
    fn load_subagent_messages_for_parent_enforces_ownership_and_handles_missing_transcript() {
        let home = TempHome::new("subagent-messages-idor");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_summaries_db(&paths.antigravity_summaries_db);
            for (id, title, parent, depth) in [
                ("root-a", "Root A", "", 0_i64),
                ("root-b", "Root B", "", 0_i64),
                ("sub-a-capped", "Capped Idle Sub", "root-a", 1_i64),
                ("sub-a-no-tx", "No Transcript Sub", "root-a", 1_i64),
                ("sub-b-other", "Other Parent Sub", "root-b", 1_i64),
            ] {
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, '[]', 'CASCADE_RUN_STATUS_IDLE', 'p1', ?3, ?4, 0, 0, ?5)",
                    (id, title, parent, depth, now_ms - 5_000),
                )
                .unwrap();
            }
        }

        let capped_tx_dir = paths
            .antigravity_brain_dir
            .join("sub-a-capped")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&capped_tx_dir).unwrap();
        std::fs::write(
            capped_tx_dir.join("transcript.jsonl"),
            [
                r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"<SYSTEM_MESSAGE>Verify A</SYSTEM_MESSAGE>"}"#,
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Verified A"}"#,
            ]
            .join("\n"),
        )
        .unwrap();

        let other_tx_dir = paths
            .antigravity_brain_dir
            .join("sub-b-other")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&other_tx_dir).unwrap();
        std::fs::write(
            other_tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Secret B"}"#,
        )
        .unwrap();

        let parent_a = Session {
            id: "root-a".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };

        // IDOR & path traversal rejected cleanly.
        assert_eq!(
            load_subagent_messages_for_parent(&paths, &parent_a, "sub-b-other", now_ms).unwrap(),
            None
        );
        assert_eq!(
            load_subagent_messages_for_parent(&paths, &parent_a, "../sub-b-other", now_ms).unwrap(),
            None
        );

        // Idle subagent outside top-10 still resolves via resolve_subagent_lineage.
        let (capped_info, capped_msgs) =
            load_subagent_messages_for_parent(&paths, &parent_a, "sub-a-capped", now_ms)
                .unwrap()
                .expect("owned off-list subagent must load");
        assert_eq!(capped_info.id, "sub-a-capped");
        assert_eq!(capped_info.parent_id, "root-a");
        assert_eq!(capped_info.name, "Capped Idle Sub");
        assert_eq!(capped_msgs.len(), 2);
        assert_eq!(capped_msgs[0].role, "system");
        assert_eq!(capped_msgs[1].content, "Verified A");

        // Missing transcript.jsonl returns empty Vec instead of error/None.
        let (no_tx_info, no_tx_msgs) =
            load_subagent_messages_for_parent(&paths, &parent_a, "sub-a-no-tx", now_ms)
                .unwrap()
                .expect("owned subagent without transcript must return empty msgs");
        assert_eq!(no_tx_info.id, "sub-a-no-tx");
        assert!(no_tx_msgs.is_empty());

        // resolve_subagent_parent_with_name resolves (root_id, name).
        assert_eq!(
            resolve_subagent_parent_with_name(&paths, "sub-a-capped").unwrap(),
            Some(("root-a".to_string(), "Capped Idle Sub".to_string()))
        );
        assert_eq!(
            resolve_subagent_parent_with_name(&paths, "root-a").unwrap(),
            None
        );
    }

    #[test]
    fn merges_cline_sessions_from_state_db_and_reads_messages_from_agent_store() {
        use crate::agent_store::{save_agent_message, save_agent_session};
        use crate::models::ChatMessage;
        use crate::settings_store::SettingsStore;

        let home = TempHome::new("cline-merge");
        let paths = WorkspacePaths::from_home(home.path());
        let hub = create_hub_db(&paths.hub_db);
        drop(hub);
        let store =
            SettingsStore::open(crate::settings_store::default_state_db_path(home.path())).unwrap();

        let cline_sess = Session {
            id: "cline-raw-1".to_string(),
            agent_type: AgentType::Cline,
            workspace_path: "/ws/cline-proj".to_string(),
            project_name: "cline-proj".to_string(),
            title: "Cline title".to_string(),
            status: SessionStatus::Idle,
            lifecycle_state: None,
            updated_at_ms: 1_700_000_000_000,
            ..Session::default()
        };
        save_agent_session(&store, &cline_sess).unwrap();

        // User metadata overrides via state.db should apply to the merged Cline session.
        crate::metadata::set_session_title(&store, "cline-raw-1", "Renamed by user").unwrap();
        crate::metadata::set_session_lifecycle(&store, "cline-raw-1", "complete").unwrap();

        let now_ms = 1_700_000_000_100;
        let snap = load_workspace_snapshot_with_store(&paths, Some(&store), now_ms).unwrap();
        let merged = snap
            .sessions
            .iter()
            .find(|s| s.id == "cline-raw-1")
            .expect("cline session merged");
        assert_eq!(merged.agent_type, AgentType::Cline);
        assert_eq!(merged.project_name, "cline-proj");
        assert_eq!(merged.title, "Renamed by user");
        assert_eq!(
            merged.lifecycle_state,
            Some(SessionLifecycleState::Complete)
        );

        // Messages for Cline sessions come from agent_store.
        let msgs = vec![
            ChatMessage {
                id: "cline-raw-1:msg-0".to_string(),
                session_id: "cline-raw-1".to_string(),
                step_index: 0,
                role: "user".to_string(),
                content: "hello".to_string(),
                agent_type: Some(AgentType::Cline),
                created_at_ms: 10,
                ..ChatMessage::default()
            },
            ChatMessage {
                id: "cline-raw-1:msg-1".to_string(),
                session_id: "cline-raw-1".to_string(),
                step_index: 1,
                role: "assistant".to_string(),
                content: "hi there".to_string(),
                agent_type: Some(AgentType::Cline),
                created_at_ms: 20,
                ..ChatMessage::default()
            },
        ];
        for m in &msgs {
            save_agent_message(&store, m).unwrap();
        }
        let loaded = load_session_messages_with_store(&paths, merged, Some(&store)).unwrap();
        let contents: Vec<&str> = loaded.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["hello", "hi there"]);

        // Without a store, Cline messages are empty (no hub fallback).
        let no_store = load_session_messages_with_store(&paths, merged, None).unwrap();
        assert!(no_store.is_empty());
    }

    #[test]
    fn snapshot_and_messages_support_cursor_and_devin_sessions() {
        let home = TempHome::new("app-agent-merge");
        let paths = WorkspacePaths::from_home(home.path());
        let hub = create_hub_db(&paths.hub_db);
        drop(hub);
        let store =
            SettingsStore::open(crate::settings_store::default_state_db_path(home.path())).unwrap();

        for (id, agent, title) in [
            ("cursor-raw-1", AgentType::Cursor, "Cursor title"),
            ("devin-raw-1", AgentType::Devin, "Devin title"),
            ("opencode-raw-1", AgentType::OpenCode, "OpenCode title"),
            ("codex-raw-1", AgentType::Codex, "Codex title"),
        ] {
            let sess = Session {
                id: id.to_string(),
                agent_type: agent.clone(),
                workspace_path: "/ws/p".to_string(),
                project_name: "p".to_string(),
                title: title.to_string(),
                status: SessionStatus::Idle,
                lifecycle_state: None,
                updated_at_ms: 1_700_000_000_000,
                ..Session::default()
            };
            crate::agent_store::save_agent_session(&store, &sess).unwrap();
        }
        crate::agent_store::save_agent_message(
            &store,
            &ChatMessage {
                id: "cursor-raw-1:msg-0".to_string(),
                session_id: "cursor-raw-1".to_string(),
                step_index: 0,
                role: "user".to_string(),
                content: "hello cursor".to_string(),
                agent_type: Some(AgentType::Cursor),
                created_at_ms: 10,
                ..ChatMessage::default()
            },
        )
        .unwrap();
        crate::agent_store::save_agent_message(
            &store,
            &ChatMessage {
                id: "devin-raw-1:msg-0".to_string(),
                session_id: "devin-raw-1".to_string(),
                step_index: 0,
                role: "user".to_string(),
                content: "hello devin".to_string(),
                agent_type: Some(AgentType::Devin),
                created_at_ms: 10,
                ..ChatMessage::default()
            },
        )
        .unwrap();
        crate::agent_store::save_agent_message(
            &store,
            &ChatMessage {
                id: "opencode-raw-1:msg-0".to_string(),
                session_id: "opencode-raw-1".to_string(),
                step_index: 0,
                role: "user".to_string(),
                content: "hello opencode".to_string(),
                agent_type: Some(AgentType::OpenCode),
                created_at_ms: 10,
                ..ChatMessage::default()
            },
        )
        .unwrap();
        crate::agent_store::save_agent_message(
            &store,
            &ChatMessage {
                id: "codex-raw-1:msg-0".to_string(),
                session_id: "codex-raw-1".to_string(),
                step_index: 0,
                role: "user".to_string(),
                content: "hello codex".to_string(),
                agent_type: Some(AgentType::Codex),
                created_at_ms: 10,
                ..ChatMessage::default()
            },
        )
        .unwrap();

        let snap =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_700_000_000_100).unwrap();
        for (id, agent) in [
            ("cursor-raw-1", AgentType::Cursor),
            ("devin-raw-1", AgentType::Devin),
            ("opencode-raw-1", AgentType::OpenCode),
            ("codex-raw-1", AgentType::Codex),
        ] {
            let merged = snap
                .sessions
                .iter()
                .find(|s| s.id == id)
                .unwrap_or_else(|| panic!("missing {id}"));
            assert_eq!(merged.agent_type, agent);
            let msgs = load_session_messages_with_store(&paths, merged, Some(&store)).unwrap();
            assert_eq!(msgs.len(), 1);
            assert_eq!(msgs[0].agent_type, Some(agent));
        }
    }

    #[test]
    fn state_agent_meta_overlays_primary_hides_all_peers_and_loads_ledger() {
        let home = TempHome::new("state-handoff");
        let paths = WorkspacePaths::from_home(home.path());
        let store = SettingsStore::open(home.path().join("state.db")).unwrap();

        {
            let conn = create_summaries_db(&paths.antigravity_summaries_db);
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                (
                    "agy-primary",
                    "Primary AGY",
                    r#"["file:///ws/app"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    "",
                    "",
                    0i64,
                    0i64,
                    0i64,
                    "2026-12-19T01:00:00Z",
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                (
                    "agy-peer-hidden",
                    "Hidden AGY Peer",
                    r#"["file:///ws/app"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    "",
                    "",
                    0i64,
                    0i64,
                    0i64,
                    "2026-12-19T01:01:00Z",
                ),
            )
            .unwrap();
        }

        crate::agent_store::save_agent_session(
            &store,
            &Session {
                id: "codex-peer-hidden".to_string(),
                agent_type: AgentType::Codex,
                workspace_path: "/ws/app".to_string(),
                project_name: "app".to_string(),
                title: "Hidden Codex Peer".to_string(),
                ..Session::default()
            },
        )
        .unwrap();

        let mut meta = crate::handoff::SessionAgentMeta {
            primary_backend_agent: Some(AgentType::Antigravity),
            active_agent: Some(AgentType::Codex),
            model: "gpt-5".to_string(),
            updated_at_ms: 1_797_645_000_000,
            ..Default::default()
        };
        meta.model_by_agent
            .insert("codex".to_string(), "gpt-5".to_string());
        meta.peer_sessions
            .insert("codex".to_string(), "codex-peer-hidden".to_string());
        meta.peer_sessions
            .insert("opencode".to_string(), "agy-peer-hidden".to_string());
        crate::handoff::save_session_agent_meta(&store, "agy-primary", &meta).unwrap();
        crate::handoff::save_multi_agent_message(
            &store,
            &ChatMessage {
                id: "agy-primary:0".to_string(),
                session_id: "agy-primary".to_string(),
                step_index: 0,
                role: "user".to_string(),
                content: "from ledger".to_string(),
                agent_type: Some(AgentType::Codex),
                backend_session_id: "codex-peer-hidden".to_string(),
                created_at_ms: 1_797_645_000_000,
                ..ChatMessage::default()
            },
        )
        .unwrap();

        let snap =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_797_645_000_100).unwrap();
        let ids: Vec<&str> = snap.sessions.iter().map(|s| s.id.as_str()).collect();
        assert!(ids.contains(&"agy-primary"));
        assert!(!ids.contains(&"codex-peer-hidden"));
        assert!(!ids.contains(&"agy-peer-hidden"));

        let primary = snap
            .sessions
            .iter()
            .find(|s| s.id == "agy-primary")
            .unwrap();
        assert!(primary.is_multi_agent);
        assert_eq!(primary.agent_type, AgentType::Codex);
        assert_eq!(primary.model, "gpt-5");

        let msgs = load_session_messages_with_store(&paths, primary, Some(&store)).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "from ledger");
        assert_eq!(msgs[0].backend_session_id, "codex-peer-hidden");
    }

    #[test]
    fn load_workspace_snapshot_populates_summaries_from_transcript_hub_fallback_and_stores() {
        let dir = TempHome::new("summary-backfill");
        let paths = WorkspacePaths::from_home(dir.path());
        let store = SettingsStore::open(dir.path().join("state.db")).unwrap();
        let now_ms = 1_797_645_100_000i64;

        // 1. Seed hub.db with fallback summary for an Antigravity session without a transcript.
        std::fs::create_dir_all(paths.hub_db.parent().unwrap()).unwrap();
        {
            let conn = rusqlite::Connection::open(&paths.hub_db).unwrap();
            conn.execute_batch("CREATE TABLE kv_records (bucket TEXT, id TEXT, payload TEXT);")
                .unwrap();
            let hub_only_payload = serde_json::json!({
                "id": "agy-hub-fallback",
                "agentType": "antigravity",
                "workspacePath": "/ws/app",
                "projectName": "app",
                "title": "Old Hub Session",
                "summary": "[AGENT_MANAGER_HANDOFF_START]\nmeta\n[AGENT_MANAGER_HANDOFF_END]\nFallback từ hub.db",
                "status": "idle",
                "updatedAt": 1_797_645_000_000i64
            })
            .to_string();
            conn.execute(
                "INSERT INTO kv_records (bucket, id, payload) VALUES ('session', 'agy-hub-fallback', ?1)",
                [hub_only_payload],
            )
            .unwrap();
        }

        // 2. Seed conversation_summaries.db with:
        //    - agy-idle: has transcript.jsonl
        //    - agy-run: running with transcript.jsonl tool activity
        //    - agy-hub-fallback: no transcript.jsonl (falls back to hub.db summary)
        //    - agy-multi: multi-agent session whose latest message lives in multi_agent_message
        std::fs::create_dir_all(paths.antigravity_summaries_db.parent().unwrap()).unwrap();
        {
            let conn = rusqlite::Connection::open(&paths.antigravity_summaries_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    workspace_uris TEXT,
                    status TEXT,
                    project_id TEXT,
                    parent_conversation_id TEXT,
                    nesting_depth INTEGER,
                    not_fully_idle INTEGER,
                    killed INTEGER,
                    last_modified_time TEXT
                );",
            )
            .unwrap();
            for (id, title, status) in [
                ("agy-idle", "Idle Session", "CASCADE_RUN_STATUS_IDLE"),
                ("agy-run", "Running Session", "CASCADE_RUN_STATUS_RUNNING"),
                (
                    "agy-hub-fallback",
                    "Old Hub Session",
                    "CASCADE_RUN_STATUS_IDLE",
                ),
                (
                    "agy-multi",
                    "Multi Agent Session",
                    "CASCADE_RUN_STATUS_IDLE",
                ),
            ] {
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, '', '', 0, 0, 0, ?5)",
                    (
                        id,
                        title,
                        r#"["file:///ws/app"]"#,
                        status,
                        "2026-12-19T01:00:00Z",
                    ),
                )
                .unwrap();
            }
        }

        // Transcript for agy-idle
        let idle_tx = paths
            .antigravity_brain_dir
            .join("agy-idle/.system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(idle_tx.parent().unwrap()).unwrap();
        std::fs::write(
            &idle_tx,
            [
                r#"{"step_index":0,"source":"USER","type":"USER_INPUT","content":"<USER_REQUEST>\nHỏi câu 1\n</USER_REQUEST>"}"#,
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Câu trả lời mới nhất của Antigravity.\nDòng 2"}"#,
            ]
            .join("\n"),
        )
        .unwrap();

        // Transcript for agy-run
        let run_tx = paths
            .antigravity_brain_dir
            .join("agy-run/.system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(run_tx.parent().unwrap()).unwrap();
        std::fs::write(
            &run_tx,
            [
                r#"{"step_index":0,"source":"USER","type":"USER_INPUT","content":"<USER_REQUEST>\nChạy kiểm tra\n</USER_REQUEST>"}"#,
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Đang tiến hành kiểm tra workspace.","tool_calls":[{"name":"run_command","args":{"CommandLine":"cargo test","toolSummary":"Chạy cargo test"}}]}"#,
            ]
            .join("\n"),
        )
        .unwrap();

        // 3. Multi-agent ledger entry for agy-multi
        let meta = crate::handoff::SessionAgentMeta {
            primary_backend_agent: Some(AgentType::Antigravity),
            active_agent: Some(AgentType::Codex),
            updated_at_ms: now_ms,
            ..Default::default()
        };
        crate::handoff::save_session_agent_meta(&store, "agy-multi", &meta).unwrap();
        crate::handoff::save_multi_agent_message(
            &store,
            &ChatMessage {
                id: "agy-multi:0".to_string(),
                session_id: "agy-multi".to_string(),
                step_index: 0,
                role: "assistant".to_string(),
                content: "Tóm tắt từ multi-agent ledger".to_string(),
                agent_type: Some(AgentType::Codex),
                created_at_ms: now_ms,
                ..ChatMessage::default()
            },
        )
        .unwrap();

        // 4. Pre-existing app-managed session in state.db with empty summary + stored message
        crate::agent_store::save_agent_session(
            &store,
            &Session {
                id: "cline-legacy".to_string(),
                agent_type: AgentType::Cline,
                workspace_path: "/ws/app".to_string(),
                project_name: "app".to_string(),
                title: "Legacy Cline".to_string(),
                updated_at_ms: now_ms,
                ..Session::default()
            },
        )
        .unwrap();
        crate::agent_store::save_agent_message(
            &store,
            &ChatMessage {
                id: "cline-legacy:msg-1".to_string(),
                session_id: "cline-legacy".to_string(),
                step_index: 1,
                role: "assistant".to_string(),
                content: "Đã backfill summary từ agent_session_message".to_string(),
                agent_type: Some(AgentType::Cline),
                created_at_ms: now_ms,
                ..ChatMessage::default()
            },
        )
        .unwrap();

        let snap = load_workspace_snapshot_with_store(&paths, Some(&store), now_ms).unwrap();
        let find = |id: &str| snap.sessions.iter().find(|s| s.id == id).unwrap();

        let idle = find("agy-idle");
        assert_eq!(idle.summary, "Câu trả lời mới nhất của Antigravity.");
        assert!(idle.activity.is_empty());

        let run = find("agy-run");
        assert_eq!(run.summary, "Đang tiến hành kiểm tra workspace.");
        assert_eq!(run.activity, "Chạy cargo test");

        let fb = find("agy-hub-fallback");
        assert_eq!(fb.summary, "Fallback từ hub.db");

        let multi = find("agy-multi");
        assert_eq!(multi.summary, "Tóm tắt từ multi-agent ledger");

        let legacy = find("cline-legacy");
        assert_eq!(
            legacy.summary,
            "Đã backfill summary từ agent_session_message"
        );
    }
}
