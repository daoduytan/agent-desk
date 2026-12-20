//! Pure, GPU-free models for Column 2 (Session Inbox, filter popover, active
//! filter pills, Needs Approval items, and Session Context Menu).

use agent_desk_core::models::{AgentType, SessionLifecycleState, SessionStatus};
use agent_desk_core::workflow::WorkflowRunStatus;
use gpui::{Pixels, Point};

use crate::icons::IconName;
use crate::sidebar_view::{project_color_name, project_icon_name};
use crate::state::{SessionStatusFilter, WorkspaceState, is_recently_finished_session};
use crate::workflow_state::checkpoint_retry_targets;

/// Default number of root threads displayed in the `Recent` / `Recently finished`
/// list before showing the `Show more` button (matches Go `SessionInboxPane`).
pub const DEFAULT_VISIBLE_RECENT_THREADS: usize = 20;
/// Increment applied each time the user clicks `Show more`.
pub const VISIBLE_RECENT_STEP: usize = 20;

/// Integrated coding agents shown in the Inbox Filter Popover, in Go display order.
#[allow(dead_code)]
pub const INTEGRATED_AGENT_FILTER_ORDER: [AgentType; 6] = [
    AgentType::Antigravity,
    AgentType::OpenCode,
    AgentType::Codex,
    AgentType::Cline,
    AgentType::Cursor,
    AgentType::Devin,
];

/// How the Session Context Menu was triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMenuSource {
    Button,
    Context,
}

/// Active Session Context Menu overlay state, rendered at the root above columns.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionContextMenuState {
    pub session_id: String,
    pub position: Point<Pixels>,
    pub source: SessionMenuSource,
}

/// Leading visual rendered before the dynamic Inbox header title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxHeaderLeading {
    None,
    ProjectIcon {
        icon: IconName,
        color: Option<String>,
    },
    StatusDot {
        active: bool,
        is_finished: bool,
    },
}

/// Dynamic header title, tooltip, and leading indicator for Column 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxHeaderModel {
    pub title: String,
    pub tooltip: String,
    pub leading: InboxHeaderLeading,
}

/// Active filter pill shown in the strip under the Inbox header.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ActiveFilterPill {
    Status(SessionStatusFilter),
    Project(String),
    Group {
        id: String,
        name: String,
    },
    Agent(AgentType),
    Lifecycle(SessionLifecycleState),
    Label {
        id: String,
        name: String,
        color: String,
    },
}

/// Actionable item shown in the `Needs approval` section above the Inbox list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxApprovalItem {
    WorkflowCheckpoint {
        run_id: String,
        template_name: String,
        step_label: String,
        session_id: Option<String>,
    },
    Permission {
        perm_id: String,
        session_id: String,
        parent_session_id: Option<String>,
        subagent_id: Option<String>,
        title: String,
        subtitle: String,
    },
}

/// Actions offered inside the Session Context Menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMenuAction {
    Open,
    CreateSubSession,
    DetachFromParent,
    SplitRight,
    SplitDown,
    TogglePin,
    Rename,
    MoveProject,
    AttachParent,
    DeleteSession,
}

/// One row in the Session Context Menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionMenuItem {
    Action {
        action: SessionMenuAction,
        icon: IconName,
        label: &'static str,
        danger: bool,
        disabled: bool,
        locked_reason: Option<&'static str>,
    },
    Divider,
}

/// Builds the dynamic Column 2 header model matching Go's `SessionInboxPane`.
pub fn build_inbox_header_model(state: &WorkspaceState, now_ms: i64) -> InboxHeaderModel {
    let status_filter = state.status_filter();
    let project_name = state
        .selected_project
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());

    if let Some(proj) = project_name {
        let group_name = state.selected_group_id.as_deref().and_then(|gid| {
            state
                .snapshot
                .groups
                .iter()
                .find(|g| g.id == gid)
                .map(|g| g.name.trim())
                .filter(|name| !name.is_empty())
        });
        let color = project_color_name(&state.project_appearance, proj).map(str::to_string);
        let icon = project_icon_name(&state.project_appearance, proj);
        let title = group_name.unwrap_or(proj).to_string();
        let tooltip = match group_name {
            Some(grp) => format!("{proj} / {grp}"),
            None => proj.to_string(),
        };
        return InboxHeaderModel {
            title,
            tooltip,
            leading: InboxHeaderLeading::ProjectIcon { icon, color },
        };
    }

    match status_filter {
        SessionStatusFilter::Running => {
            let active = state
                .filtered_sessions_without_status()
                .into_iter()
                .any(|s| {
                    matches!(
                        state.effective_session_status(s),
                        SessionStatus::Running | SessionStatus::WaitingPermission
                    )
                });
            InboxHeaderModel {
                title: "Running sessions".to_string(),
                tooltip: "Running sessions".to_string(),
                leading: InboxHeaderLeading::StatusDot {
                    active,
                    is_finished: false,
                },
            }
        }
        SessionStatusFilter::RecentlyFinished => {
            let active = state
                .filtered_sessions_without_status()
                .into_iter()
                .any(|s| {
                    is_recently_finished_session(
                        state.effective_session_status(s),
                        s.last_completed_at_ms,
                        now_ms,
                    )
                });
            InboxHeaderModel {
                title: "Recently finished".to_string(),
                tooltip: "Recently finished".to_string(),
                leading: InboxHeaderLeading::StatusDot {
                    active,
                    is_finished: true,
                },
            }
        }
        SessionStatusFilter::All => InboxHeaderModel {
            title: "All sessions".to_string(),
            tooltip: "All sessions".to_string(),
            leading: InboxHeaderLeading::None,
        },
    }
}

/// Lists the active filter pills displayed under the Inbox header.
#[allow(dead_code)]
pub fn active_filter_pills(state: &WorkspaceState) -> Vec<ActiveFilterPill> {
    let mut pills = Vec::new();
    let status_filter = state.status_filter();
    if status_filter != SessionStatusFilter::All {
        pills.push(ActiveFilterPill::Status(status_filter));
    }
    if let Some(proj) = state
        .selected_project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        pills.push(ActiveFilterPill::Project(proj.to_string()));
    }
    if let Some(gid) = state.selected_group_id.as_deref() {
        let name = state
            .snapshot
            .groups
            .iter()
            .find(|g| g.id == gid)
            .map(|g| g.name.clone())
            .unwrap_or_else(|| gid.to_string());
        pills.push(ActiveFilterPill::Group {
            id: gid.to_string(),
            name,
        });
    }
    if let Some(agent) = state.selected_agent.clone() {
        pills.push(ActiveFilterPill::Agent(agent));
    }
    if let Some(lc) = state.selected_lifecycle {
        pills.push(ActiveFilterPill::Lifecycle(lc));
    }
    if let Some(label_id) = state.selected_label_id.as_deref()
        && let Some(label) = state.snapshot.labels.iter().find(|l| l.id == label_id)
    {
        pills.push(ActiveFilterPill::Label {
            id: label.id.clone(),
            name: label.name.clone(),
            color: label.color.clone(),
        });
    }
    pills
}

/// Returns the number of active filters for the Inbox filter button badge.
#[allow(dead_code)]
pub fn active_filter_count(state: &WorkspaceState) -> usize {
    active_filter_pills(state).len()
}

/// Formats the filter badge counter, capping at `"99+"`.
#[allow(dead_code)]
pub fn format_badge_count(count: usize) -> String {
    if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    }
}

/// Collects workflow checkpoints and pending permissions for the `Needs approval` section.
pub fn collect_needs_approval_items(state: &WorkspaceState) -> Vec<InboxApprovalItem> {
    let mut items = Vec::new();
    for run in &state.workflows.runs {
        if run.status != WorkflowRunStatus::WaitingCheckpoint {
            continue;
        }
        let template_name = if !run.template_name.trim().is_empty() {
            run.template_name.trim().to_string()
        } else if !run.name.trim().is_empty() {
            run.name.trim().to_string()
        } else {
            "Workflow".to_string()
        };
        let step_label = usize::try_from(run.current_step_index)
            .ok()
            .and_then(|idx| run.steps.get(idx))
            .map(|step| {
                let title = step.spec.title.trim();
                if title.is_empty() {
                    format!("Step {}", run.current_step_index.saturating_add(1))
                } else {
                    title.to_string()
                }
            })
            .or_else(|| {
                checkpoint_retry_targets(run)
                    .last()
                    .map(|(_, label)| label.clone())
            })
            .unwrap_or_else(|| "Checkpoint waiting".to_string());
        let session_id = [
            run.current_session_id.as_str(),
            run.attached_session_id.as_str(),
            run.waiting_target_session_id.as_str(),
        ]
        .into_iter()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_string);
        items.push(InboxApprovalItem::WorkflowCheckpoint {
            run_id: run.id.clone(),
            template_name,
            step_label,
            session_id,
        });
    }

    let mut perms: Vec<_> = state.pending_permissions.values().collect();
    perms.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    for perm in perms {
        let effective_sid = perm.effective_session_id().to_string();
        let parent_session_id = perm
            .parent_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let subagent_id = parent_session_id.is_some().then(|| perm.session_id.clone());
        let session_title = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == effective_sid)
            .map(|s| s.title.trim())
            .filter(|t| !t.is_empty())
            .unwrap_or("Session");
        let title = if let Some(sub_name) = perm
            .subagent_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            format!("{session_title} · {sub_name}")
        } else {
            session_title.to_string()
        };
        let subtitle = if !perm.summary.trim().is_empty() {
            perm.summary.trim().to_string()
        } else if !perm.tool_name.trim().is_empty() {
            perm.tool_name.trim().to_string()
        } else {
            "Approval required".to_string()
        };
        items.push(InboxApprovalItem::Permission {
            perm_id: perm.id.clone(),
            session_id: effective_sid,
            parent_session_id,
            subagent_id,
            title,
            subtitle,
        });
    }
    items
}

/// Returns a user-facing blocker message when deleting `session_id` is forbidden.
pub fn session_delete_blocker(state: &WorkspaceState, session_id: &str) -> Option<&'static str> {
    if state.has_active_workflow_for_session(session_id) {
        return Some("Blocked by an active workflow run");
    }
    if let Some(sess) = state.snapshot.sessions.iter().find(|s| s.id == session_id)
        && matches!(
            state.effective_session_status(sess),
            SessionStatus::Running | SessionStatus::WaitingPermission
        )
    {
        return Some("Stop the session before deleting");
    }
    if state
        .queued_prompts
        .get(session_id)
        .is_some_and(|queue| !queue.is_empty())
    {
        return Some("Clear queued prompts before deleting");
    }
    None
}

/// Builds the ordered list of rows for the right-click / `⋯` Session Context Menu.
pub fn build_session_context_menu_items(
    state: &WorkspaceState,
    session_id: &str,
) -> Vec<SessionMenuItem> {
    let Some(sess) = state.snapshot.sessions.iter().find(|s| s.id == session_id) else {
        return Vec::new();
    };
    let is_pinned = sess.pinned_at_ms.is_some();
    let has_parent =
        !sess.parent_session_id.trim().is_empty() && sess.parent_session_id.trim() != sess.id;
    let can_create_sub =
        sess.agent_type == AgentType::Antigravity && !sess.workspace_path.trim().is_empty();
    let can_attach = !has_parent && state.can_attach_parent(session_id);
    let blocker = session_delete_blocker(state, session_id);

    let mut items = Vec::new();
    items.push(SessionMenuItem::Action {
        action: SessionMenuAction::Open,
        icon: IconName::ArrowRight,
        label: "Open",
        danger: false,
        disabled: false,
        locked_reason: None,
    });
    if can_create_sub {
        items.push(SessionMenuItem::Action {
            action: SessionMenuAction::CreateSubSession,
            icon: IconName::GitBranchPlus,
            label: "Create sub-session",
            danger: false,
            disabled: false,
            locked_reason: None,
        });
    }
    if has_parent {
        items.push(SessionMenuItem::Action {
            action: SessionMenuAction::DetachFromParent,
            icon: IconName::X,
            label: "Detach from parent",
            danger: false,
            disabled: false,
            locked_reason: None,
        });
    }

    items.push(SessionMenuItem::Divider);
    items.push(SessionMenuItem::Action {
        action: SessionMenuAction::SplitRight,
        icon: IconName::Columns2,
        label: "Split right",
        danger: false,
        disabled: false,
        locked_reason: None,
    });
    items.push(SessionMenuItem::Action {
        action: SessionMenuAction::SplitDown,
        icon: IconName::Rows2,
        label: "Split down",
        danger: false,
        disabled: false,
        locked_reason: None,
    });

    items.push(SessionMenuItem::Divider);
    items.push(SessionMenuItem::Action {
        action: SessionMenuAction::TogglePin,
        icon: IconName::Pin,
        label: if is_pinned {
            "Unpin session"
        } else {
            "Pin session"
        },
        danger: false,
        disabled: false,
        locked_reason: None,
    });
    items.push(SessionMenuItem::Action {
        action: SessionMenuAction::Rename,
        icon: IconName::Pencil,
        label: "Rename",
        danger: false,
        disabled: false,
        locked_reason: None,
    });
    items.push(SessionMenuItem::Action {
        action: SessionMenuAction::MoveProject,
        icon: IconName::Folder,
        label: "Move to project",
        danger: false,
        disabled: false,
        locked_reason: None,
    });
    if can_attach {
        items.push(SessionMenuItem::Action {
            action: SessionMenuAction::AttachParent,
            icon: IconName::GitBranch,
            label: "Attach to parent",
            danger: false,
            disabled: false,
            locked_reason: None,
        });
    }

    items.push(SessionMenuItem::Divider);
    items.push(SessionMenuItem::Action {
        action: SessionMenuAction::DeleteSession,
        icon: IconName::Trash,
        label: "Delete session",
        danger: true,
        disabled: blocker.is_some(),
        locked_reason: blocker,
    });

    items
}

/// Estimates menu pixel height for viewport clamping.
pub fn session_menu_height_px(items: &[SessionMenuItem]) -> f32 {
    let mut h = 8.0f32; // top + bottom p(4)
    for item in items {
        h += match item {
            SessionMenuItem::Action { .. } => 30.0,
            SessionMenuItem::Divider => 9.0,
        };
    }
    h
}

/// Strips light Markdown markers so a session summary reads cleanly on one line.
pub fn strip_markdown_summary(raw: &str) -> String {
    let mut out = String::new();
    for part in raw.split_whitespace() {
        let cleaned = part.trim_matches(|c: char| matches!(c, '*' | '_' | '`' | '#' | '~' | '>'));
        if cleaned.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(cleaned);
    }
    out
}

/// Strict `Escape` dismissal order for floating overlays (above modals).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayEscapeTarget {
    None,
    SessionMenu,
    InboxFilter,
    SidebarPopover,
}

/// Resolves which floating overlay `Escape` closes first.
pub fn resolve_overlay_escape(
    has_session_menu: bool,
    has_inbox_filter: bool,
    has_sidebar_popover: bool,
) -> OverlayEscapeTarget {
    if has_session_menu {
        OverlayEscapeTarget::SessionMenu
    } else if has_inbox_filter {
        OverlayEscapeTarget::InboxFilter
    } else if has_sidebar_popover {
        OverlayEscapeTarget::SidebarPopover
    } else {
        OverlayEscapeTarget::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{InboxRow, SessionStatusFilter, WorkspaceState};
    use agent_desk_core::acp::PendingPermissionInfo;
    use agent_desk_core::models::{
        AgentType, Session, SessionGroup, SessionLabel, SessionLifecycleState, SessionStatus,
        WorkspaceSnapshot,
    };
    use agent_desk_core::workflow::{WorkflowRun, WorkflowRunStatus};

    fn make_session(id: &str) -> Session {
        Session {
            id: id.to_string(),
            title: format!("Session {id}"),
            project_name: "Alpha".to_string(),
            workspace_path: "/tmp/alpha".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            lifecycle_state: SessionLifecycleState::Active,
            updated_at_ms: 1_000,
            ..Session::default()
        }
    }

    #[test]
    fn agent_filter_combines_with_project_status_and_clears() {
        let mut s_agy = make_session("s-agy");
        s_agy.agent_type = AgentType::Antigravity;
        let mut s_codex = make_session("s-codex");
        s_codex.agent_type = AgentType::Codex;
        s_codex.status = SessionStatus::Running;
        let mut s_codex_beta = make_session("s-codex-beta");
        s_codex_beta.project_name = "Beta".to_string();
        s_codex_beta.agent_type = AgentType::Codex;
        s_codex_beta.status = SessionStatus::Running;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s_agy, s_codex, s_codex_beta],
            ..WorkspaceSnapshot::default()
        });
        state.visible_recent_count = 40;
        state.set_agent_filter(Some(AgentType::Codex));
        assert!(state.has_active_filters());
        assert_eq!(state.visible_recent_count, DEFAULT_VISIBLE_RECENT_THREADS);
        assert_eq!(state.filtered_sessions().len(), 2);

        state.select_project(Some("Alpha".to_string()));
        state.set_status_filter(SessionStatusFilter::Running);
        let filtered: Vec<&str> = state
            .filtered_sessions()
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(filtered, vec!["s-codex"]);
        assert_eq!(state.filtered_sessions_without_status().len(), 1);

        state.clear_filters();
        assert!(!state.has_active_filters());
        assert_eq!(state.selected_agent, None);
        assert_eq!(state.filtered_sessions().len(), 3);
    }

    #[test]
    fn show_more_pagination_slices_by_root_thread_without_splitting_children() {
        let mut sessions = Vec::new();
        for i in 0..22 {
            let mut root = make_session(&format!("r-{i:02}"));
            root.updated_at_ms = 10_000 - i * 10;
            sessions.push(root);
        }
        for c in 0..2 {
            let mut child = make_session(&format!("c-{c}"));
            child.parent_session_id = "r-00".to_string();
            child.updated_at_ms = 9_999 - c;
            sessions.push(child);
        }

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions,
            ..WorkspaceSnapshot::default()
        });
        let rows = state.build_inbox_rows_at(20_000);
        let root_count = rows
            .iter()
            .filter(|row| {
                matches!(
                    row,
                    InboxRow::Session {
                        is_child: false,
                        ..
                    }
                )
            })
            .count();
        let child_count = rows
            .iter()
            .filter(|row| matches!(row, InboxRow::Session { is_child: true, .. }))
            .count();
        assert_eq!(root_count, DEFAULT_VISIBLE_RECENT_THREADS);
        assert_eq!(child_count, 2);
        assert_eq!(rows.last(), Some(&InboxRow::ShowMore { remaining: 2 }));

        state.load_more_inbox_sessions();
        let rows_all = state.build_inbox_rows_at(20_000);
        let root_all = rows_all
            .iter()
            .filter(|row| {
                matches!(
                    row,
                    InboxRow::Session {
                        is_child: false,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(root_all, 22);
        assert!(
            !rows_all
                .iter()
                .any(|r| matches!(r, InboxRow::ShowMore { .. }))
        );

        state.set_agent_filter(Some(AgentType::Antigravity));
        assert_eq!(state.visible_recent_count, DEFAULT_VISIBLE_RECENT_THREADS);
    }

    #[test]
    fn recently_finished_sorts_by_latest_completed_at_across_thread_and_paginates() {
        let now = 1_700_000_000_000_i64;
        let mut s_old = make_session("s-old");
        s_old.last_completed_at_ms = Some(now - 300_000);

        let mut s_parent = make_session("s-parent");
        s_parent.last_completed_at_ms = Some(now - 400_000);
        let mut s_child = make_session("s-child");
        s_child.parent_session_id = "s-parent".to_string();
        s_child.last_completed_at_ms = Some(now - 10_000);

        let mut s_mid = make_session("s-mid");
        s_mid.last_completed_at_ms = Some(now - 60_000);

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s_old, s_parent, s_child, s_mid],
            ..WorkspaceSnapshot::default()
        });
        state.set_status_filter(SessionStatusFilter::RecentlyFinished);
        state.visible_recent_count = 2;

        let rows = state.build_inbox_rows_at(now);
        assert!(
            !rows
                .iter()
                .any(|r| matches!(r, InboxRow::SectionHeader { .. }))
        );
        let root_ids: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r {
                InboxRow::Session {
                    session_index,
                    is_child: false,
                    ..
                } => Some(state.snapshot.sessions[*session_index].id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(root_ids, vec!["s-parent", "s-mid"]);
        assert_eq!(rows.last(), Some(&InboxRow::ShowMore { remaining: 1 }));
    }

    #[test]
    fn unread_completed_marks_background_turn_skips_active_and_clears_on_select() {
        let now = 1_700_000_000_000_i64;
        let s_active = make_session("s-active");
        let s_bg = make_session("s-bg");

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s_active.clone(), s_bg.clone()],
            ..WorkspaceSnapshot::default()
        });
        state.synthetic_sessions.insert("s-active".into(), s_active);
        state.synthetic_sessions.insert("s-bg".into(), s_bg);
        state.select_session("s-active".to_string());

        state.apply_acp_event(
            agent_desk_core::acp::AcpEvent::TurnCompleted {
                session_id: "s-active".to_string(),
                cancelled: false,
                error: None,
            },
            now,
        );
        assert!(!state.is_session_unread_completed("s-active"));
        assert_eq!(state.snapshot.sessions[0].last_completed_at_ms, Some(now));

        state.apply_acp_event(
            agent_desk_core::acp::AcpEvent::TurnCompleted {
                session_id: "s-bg".to_string(),
                cancelled: false,
                error: None,
            },
            now,
        );
        assert!(state.is_session_unread_completed("s-bg"));
        assert!(state.has_unread_recently_finished(now + 1_000));

        state.select_session("s-bg".to_string());
        assert!(!state.is_session_unread_completed("s-bg"));
        assert!(!state.has_unread_recently_finished(now + 1_000));
    }

    #[test]
    fn session_delete_blocker_blocks_running_waiting_queued_and_active_workflow() {
        let mut s_idle = make_session("s-idle");
        let mut s_run = make_session("s-run");
        s_run.status = SessionStatus::Running;
        let mut s_wf = make_session("s-wf");
        s_wf.status = SessionStatus::Idle;
        let s_queued = make_session("s-queued");

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s_idle.clone(), s_run, s_wf, s_queued],
            ..WorkspaceSnapshot::default()
        });
        state.enqueue_prompt("s-queued", "follow up".into(), None);
        state.workflows.runs.push(WorkflowRun {
            id: "run-1".to_string(),
            status: WorkflowRunStatus::Running,
            current_session_id: "s-wf".to_string(),
            ..WorkflowRun::default()
        });

        assert!(session_delete_blocker(&state, "s-idle").is_none());
        assert!(session_delete_blocker(&state, "s-run").is_some());
        assert!(session_delete_blocker(&state, "s-queued").is_some());
        assert!(session_delete_blocker(&state, "s-wf").is_some());

        let items = build_session_context_menu_items(&state, "s-run");
        let delete_item = items.iter().find_map(|item| match item {
            SessionMenuItem::Action {
                action: SessionMenuAction::DeleteSession,
                disabled,
                locked_reason,
                ..
            } => Some((*disabled, *locked_reason)),
            _ => None,
        });
        assert_eq!(delete_item.map(|(d, _)| d), Some(true));
        assert!(delete_item.and_then(|(_, r)| r).is_some());

        s_idle.parent_session_id = "s-run".to_string();
        let items_idle = build_session_context_menu_items(&state, "s-idle");
        assert!(items_idle.iter().any(|item| matches!(
            item,
            SessionMenuItem::Action {
                action: SessionMenuAction::DeleteSession,
                disabled: false,
                locked_reason: None,
                ..
            }
        )));
    }

    #[test]
    fn inbox_header_model_and_active_filter_pills_reflect_scope() {
        let mut s = make_session("s1");
        s.group_id = "g1".to_string();
        s.label_ids = vec!["l1".to_string()];
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s],
            groups: vec![SessionGroup {
                id: "g1".to_string(),
                project_id: "p1".to_string(),
                name: "UI Polish".to_string(),
            }],
            labels: vec![SessionLabel {
                id: "l1".to_string(),
                name: "Bug".to_string(),
                color: "red".to_string(),
            }],
            ..WorkspaceSnapshot::default()
        });

        assert_eq!(
            build_inbox_header_model(&state, 10_000).title,
            "All sessions"
        );
        state.set_status_filter(SessionStatusFilter::Running);
        assert_eq!(
            build_inbox_header_model(&state, 10_000).title,
            "Running sessions"
        );
        state.set_status_filter(SessionStatusFilter::RecentlyFinished);
        assert_eq!(
            build_inbox_header_model(&state, 10_000).title,
            "Recently finished"
        );

        state.select_project(Some("Alpha".to_string()));
        assert_eq!(build_inbox_header_model(&state, 10_000).title, "Alpha");
        state.select_group(Some("g1".to_string()));
        assert_eq!(build_inbox_header_model(&state, 10_000).title, "UI Polish");

        state.set_agent_filter(Some(AgentType::OpenCode));
        state.toggle_lifecycle(SessionLifecycleState::Active);
        state.toggle_label("l1".to_string());
        assert_eq!(active_filter_count(&state), 6);
        assert_eq!(active_filter_pills(&state).len(), 6);
    }

    #[test]
    fn collect_needs_approval_items_includes_checkpoints_and_permissions() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![make_session("s1")],
            ..WorkspaceSnapshot::default()
        });
        state.workflows.runs.push(WorkflowRun {
            id: "wf-cp".to_string(),
            template_name: "Ship PR".to_string(),
            status: WorkflowRunStatus::WaitingCheckpoint,
            attached_session_id: "s1".to_string(),
            current_step_index: 1,
            ..WorkflowRun::default()
        });
        state.pending_permissions.insert(
            "perm-1".to_string(),
            PendingPermissionInfo {
                id: "perm-1".to_string(),
                session_id: "s1".to_string(),
                tool_name: "run_command".to_string(),
                summary: "Run tests".to_string(),
                args_json: "{}".to_string(),
                created_at_ms: 100,
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
            },
        );
        let items = collect_needs_approval_items(&state);
        assert_eq!(items.len(), 2);
        assert!(
            items
                .iter()
                .any(|i| matches!(i, InboxApprovalItem::WorkflowCheckpoint { .. }))
        );
        assert!(
            items
                .iter()
                .any(|i| matches!(i, InboxApprovalItem::Permission { .. }))
        );
    }

    #[test]
    fn overlay_dismiss_priority_closes_context_menu_then_filter_then_sidebar() {
        assert_eq!(
            resolve_overlay_escape(true, true, true),
            OverlayEscapeTarget::SessionMenu
        );
        assert_eq!(
            resolve_overlay_escape(false, true, true),
            OverlayEscapeTarget::InboxFilter
        );
        assert_eq!(
            resolve_overlay_escape(false, false, true),
            OverlayEscapeTarget::SidebarPopover
        );
        assert_eq!(
            resolve_overlay_escape(false, false, false),
            OverlayEscapeTarget::None
        );
    }

    #[test]
    fn format_badge_and_strip_markdown_summary_behave_cleanly() {
        assert_eq!(format_badge_count(3), "3");
        assert_eq!(format_badge_count(99), "99");
        assert_eq!(format_badge_count(120), "99+");
        assert_eq!(
            strip_markdown_summary("**Fixed** `bug` in _parser_ ## now"),
            "Fixed bug in parser now"
        );
    }
}
