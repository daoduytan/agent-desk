use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_desk_core::acp::manager::{
    SessionCreateFailedCallback, SessionCreatedCallback, StartSessionOptions,
};
use agent_desk_core::acp::{
    AcpEvent, AcpUpdateKind, AgentRuntime, PendingPermissionInfo, build_acp_prompt_text,
};
use agent_desk_core::agent_store::delete_agent_session;
use agent_desk_core::antigravity_ls::cancel_cascade_direct;
use agent_desk_core::attachments::{
    ATTACHMENT_KIND_UPLOAD, ATTACHMENT_KIND_WORKSPACE, AttachmentError,
    EMPTY_ATTACHMENT_PROMPT_FALLBACK, MAX_IMAGE_ATTACHMENT_BYTES, MessageAttachmentBinding,
    ResolvedPromptAttachment, bind_attachments_to_session, delete_draft_attachment,
    get_attachment_record_with_hub_fallback, record_message_attachment_binding,
    remove_message_attachment_binding, save_uploaded_attachment,
};
use agent_desk_core::auto_approve::{AutoApproveManager, AutoApproveScope, normalize_project_key};
use agent_desk_core::branch::{
    build_branch_handoff_prompt, filter_messages_up_to_step, strip_nested_handoff_blocks,
};
use agent_desk_core::desktop_notifications::{
    DesktopNotificationAction, DesktopNotificationEvent, DesktopNotificationService,
    DesktopNotificationSettingsPatch, default_desktop_notification_backend,
    plan_desktop_notification,
};
use agent_desk_core::gitdiff::{
    collect_session_diff_scope, compute_workspace_diff_summary, compute_workspace_file_diff,
};
use agent_desk_core::handoff::{
    HandoffDispatchRequest, delete_multi_agent_session_data, dispatch_session_prompt,
};
use agent_desk_core::keepawake::KeepAwakeManager;
use agent_desk_core::metadata::{
    MAX_GROUP_NAME_CHARS, MAX_LABELS_PER_SESSION, MetadataError, StateOverrides,
    VALID_LABEL_COLORS, create_group, create_label, delete_group, delete_label, delete_session,
    ensure_default_labels_seeded, link_new_session_group_raw, link_new_session_parent_raw,
    resolve_root_session_id, save_session_branch_and_parent, session_belongs_to_project,
    set_session_group, set_session_labels, set_session_lifecycle, set_session_parent,
    set_session_pin, set_session_project, set_session_title, update_group_and_sessions,
    update_label,
};
use agent_desk_core::model_catalog::save_cached_model_catalog;
use agent_desk_core::models::{
    AgentType, ChatMessage, PromptAttachment, Session, SessionBranchOrigin, SessionGroup,
    SessionLabel, SessionLifecycleState, SessionStatus, SubagentInfo, WorkspaceSnapshot,
};
use agent_desk_core::network::AccessEndpoint;
use agent_desk_core::questions::{AskQuestionAnswer, split_recommended_option};
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::skills::discover_installed_skills;
use agent_desk_core::spotlight::compute_highlight_ranges;
use agent_desk_core::tunnel::TunnelState;
use agent_desk_core::voice::engine::{DesktopVoiceRuntime, MacOsSayBackend};
use agent_desk_core::voice::macos_stt::default_desktop_stt_backend;
use agent_desk_core::workflow::{
    MAX_FINISHED_WORKFLOW_RUNS_IN_STATE, StartRunInput, WorkflowError,
};
use agent_desk_core::workspace::{
    SUBAGENT_STOP_GUARD_MS, WorkspacePaths, WorkspaceSnapshotWithMeta,
    effective_hidden_projects_list, load_session_messages_with_store,
    load_subagent_messages_for_parent, load_workspace_snapshot_with_meta, read_state_overrides,
};
use agent_desk_core::workspace_files::{
    WorkspaceFileCache, list_workspace_files, resolve_prompt_attachments,
    resolve_workspace_regular_file, validate_attachment_workspace_root,
};
use agent_desk_server::{
    EmbeddedServerHandle, HOOK_PERM_ID_PREFIX, ServerRuntimeStatus, ServerUiEvent,
    StopSubagentOutcome, is_external_permission_id, is_ls_permission_id,
};
use gpui::{
    AnimationExt as _, AnyElement, AnyWindowHandle, App, BoxShadow, ClipboardItem, Context, Div,
    ElementId, Entity, FocusHandle, FontWeight, Image, ImageFormat, IntoElement, KeyDownEvent,
    ListAlignment, ListState, MouseButton, MouseDownEvent, ObjectFit, PathPromptOptions, Pixels,
    Point, Render, Rgba, ScrollHandle, SharedString, Stateful, Subscription, Task, Window,
    deferred, div, img, point, prelude::*, px, rgb, rgba,
};

use crate::attachment_state::{
    ActiveAtMentionQuery, AttachmentUiState, ComposerAttachmentItem, ComposerAttachmentStatus,
    ComposerDraftContext, format_attachment_size, has_workspace_attachment_for, is_base_query_char,
    is_valid_preceding_boundary, merge_queued_attachments,
};

use crate::automation_state::{
    AutomationEditorField, apply_automation_engine_availability,
    automation_session_delete_guard_message,
};
use crate::composer::ComposerView;
use crate::desktop_ux_view::{
    ActiveSplitDrag, composer_allows_empty_submit, resolve_shortcut_dispatch,
};
use crate::inbox_state::{OverlayEscapeTarget, SessionContextMenuState, resolve_overlay_escape};
use crate::notifications::{
    DesktopNotificationState, build_permission_notification_event, build_turn_notification_event,
};
use crate::project_manager_state::ProjectManagerTab;
use crate::quote_reply::{compose_prompt_with_quote, detect_leading_skill_token};
use crate::shell_layout::{self, ColumnResizeDrag, DiffSplitDrag, ResizeColumn};
use crate::shortcuts::{ShortcutsModalTab, load_shortcut_overrides, resolve_effective_bindings};
use crate::sidebar_view::SidebarPopoverState;
use crate::split_layout::{SplitDirection, SplitWorkspaceLayout, SplitWorkspaceManager};
use crate::state::{
    ActiveHeaderPopover, ActiveModal, ChatRow, ChatViewMode, ComposerEligibility, DiffFilter,
    DiffRow, ImageLightboxState, InboxRow, InlineRenameState, NewSessionDraft, QueuedPrompt,
    SpotlightActionKind, SpotlightBadgeTone, SpotlightContextActionId, SpotlightItem,
    SpotlightItemKind, SpotlightPaneFocus, SpotlightRow, SpotlightStatusDot, SpotlightTypeFilter,
    StreamingTurn, WorkspaceState, build_spotlight_context_actions, build_spotlight_preview,
    chat_load_more_splice, format_relative_time, is_subagent_info_active, normalize_subagent_id,
};
use crate::theme;
use crate::ui_kit;
use crate::voice_state::{DesktopVoiceState, VoiceTarget, resolve_active_voice_target};
use crate::workflow_state::{
    WORKFLOW_ATTACH_SEARCH_MIN_TEMPLATES, WorkflowAttachCombineMode, WorkflowAttachDraft,
    WorkflowStepEditorTarget, WorkflowTab, can_send_with_attach,
    filter_workflow_templates_by_query, filter_workflow_templates_for_project,
    format_workflow_step_summary, workflow_starter_presets,
};
use crate::workflow_view::{
    BackgroundWorkflowReloadResolution, active_attach_project_context,
    active_attach_workspace_filter, apply_workflow_engine_availability,
    collect_workflow_attachable_sessions, composer_attach_exclude_session_id,
    execute_start_run_blocking, format_workflow_error, is_active_session_busy_for_workflow,
    is_workflow_attach_disabled, resolve_background_workflow_reload,
    session_mutation_workflow_error_code, should_refresh_workflows_on_error,
    should_retain_queued_prompt_on_workflow_guard, workflow_offline_banner_text,
};

gpui::actions!(
    agent_desk,
    [
        Quit,
        CloseWindow,
        ReloadWorkspace,
        ToggleSidebar,
        ToggleRightPane,
        ToggleSpotlight
    ]
);

const TOOL_SUMMARY_MAX_CHARS: usize = 80;
const BRANCH_PREVIEW_MAX_CHARS: usize = 72;
const PROJECT_AUTO_APPROVE_MAX_CHARS: usize = 20;
const MAX_DISPLAYED_WARNINGS: usize = 3;
const MSG_LOAD_ERR_PREFIX: &str = "Không thể tải tin nhắn:";
const AUTO_APPROVE_ERR_PREFIX: &str = "Auto-Approve lỗi:";
const SUBAGENT_POLL_INTERVAL: Duration = Duration::from_secs(3);
const SUBAGENT_STOPPED_SUMMARY: &str = "Đã dừng bởi người dùng";

/// Formats the Project-scoped Auto-Approve pill label with UTF-8 char-safe truncation.
#[cfg_attr(not(test), allow(dead_code))]
pub fn project_auto_approve_label(project: &str, enabled: bool) -> String {
    let clean = truncate_chars(project, PROJECT_AUTO_APPROVE_MAX_CHARS);
    let status = if enabled { "On" } else { "Off" };
    if clean.is_empty() {
        format!("Auto-Approve: {status}")
    } else {
        format!("{clean}: Auto-Approve {status}")
    }
}

/// Formats the Session header Auto-Approve badge distinguishing direct override vs inherited scope.
pub fn session_auto_approve_badge(direct: bool, source: Option<AutoApproveScope>) -> &'static str {
    if direct {
        "Auto-Approve: On"
    } else {
        match source {
            Some(AutoApproveScope::Session) => "Auto-Approve: On",
            Some(AutoApproveScope::Project) => "Auto-Approve · Project",
            Some(AutoApproveScope::Global) => "Auto-Approve · Global",
            None => "Auto-Approve: Off",
        }
    }
}

fn collect_session_projects(state: &WorkspaceState) -> HashMap<String, String> {
    let mut session_projects = HashMap::new();
    for sess in state
        .snapshot
        .sessions
        .iter()
        .chain(state.synthetic_sessions.values())
    {
        let project = sess.project_name.trim();
        if !project.is_empty() {
            session_projects
                .entry(sess.id.clone())
                .or_insert_with(|| project.to_string());
        }
    }
    session_projects
}

/// Maps a label color name (`ValidLabelColors`) to a 24-bit RGB hex color.
pub fn label_color_rgb(color: &str) -> u32 {
    match color.trim().to_ascii_lowercase().as_str() {
        "blue" => 0x3b82f6,
        "red" => 0xef4444,
        "purple" => 0xa855f7,
        "amber" => 0xf59e0b,
        "green" => 0x22c55e,
        "teal" => 0x14b8a6,
        "pink" => 0xec4899,
        "slate" => 0x64748b,
        _ => 0x71717a,
    }
}

/// Returns the English status label and accent RGB color for a session status.
#[cfg(test)]
pub fn status_badge_meta(status: &SessionStatus) -> (&'static str, u32) {
    match status {
        SessionStatus::Running => ("Running", 0x22c55e),
        SessionStatus::WaitingPermission => ("Approval", 0xf59e0b),
        SessionStatus::Idle => ("Ready", 0x71717a),
        SessionStatus::Error => ("Error", 0xef4444),
    }
}

/// Returns the Inbox pill label and RGB color, distinguishing `"Subagents"` from direct `"Running"`.
#[cfg(test)]
pub fn inbox_status_badge_meta(
    status: &SessionStatus,
    waiting_subagents: bool,
) -> (&'static str, u32) {
    if *status == SessionStatus::Running && waiting_subagents {
        ("Subagents", 0x06b6d4)
    } else {
        status_badge_meta(status)
    }
}

#[cfg(test)]
pub(crate) fn subagent_status_badge_meta(sub: &SubagentInfo) -> (&'static str, u32) {
    if sub.has_pending_permission || sub.status == SessionStatus::WaitingPermission {
        ("Approval", 0xf59e0b)
    } else if sub.status == SessionStatus::Running {
        ("Running", 0x22c55e)
    } else if sub.status == SessionStatus::Error {
        ("Error", 0xef4444)
    } else {
        ("Idle", 0x71717a)
    }
}

pub(crate) fn is_subagent_active(sub: &SubagentInfo) -> bool {
    is_subagent_info_active(sub)
}

fn truncate_prefix_raw(raw: &str, max_chars: usize) -> String {
    raw.chars().take(max_chars).collect()
}

pub(crate) fn subagent_display_name(sub_id: &str, sub: Option<&SubagentInfo>) -> String {
    if let Some(name) = sub.map(|s| s.name.trim()).filter(|name| !name.is_empty()) {
        return name.to_string();
    }
    let prefix = truncate_prefix_raw(sub_id.trim(), 8);
    if prefix.is_empty() {
        "Subagent".to_string()
    } else {
        format!("Subagent #{prefix}")
    }
}

/// Builds the concise Inbox active-subagent summary line and `has_waiting_permission` indicator color flag.
pub fn inbox_active_subagents_summary(subagents: &[SubagentInfo]) -> Option<(String, bool)> {
    let active: Vec<&SubagentInfo> = subagents
        .iter()
        .filter(|sub| is_subagent_active(sub))
        .collect();
    if active.is_empty() {
        return None;
    }
    let has_waiting_perm = active
        .iter()
        .any(|sub| sub.has_pending_permission || sub.status == SessionStatus::WaitingPermission);
    let names: Vec<String> = active
        .iter()
        .take(2)
        .map(|sub| {
            let trimmed = sub.name.trim();
            if trimmed.is_empty() {
                format!("#{}", truncate_prefix_raw(sub.id.trim(), 8))
            } else {
                trimmed.to_string()
            }
        })
        .collect();
    let extra = active.len().saturating_sub(2);
    let line = if extra > 0 {
        format!("Working: {} (+{extra})", names.join(", "))
    } else {
        format!("Working: {}", names.join(", "))
    };
    Some((line, has_waiting_perm))
}

fn permission_subagent_badge_label(perm: &PendingPermissionInfo) -> Option<String> {
    perm.parent_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let name = perm
        .subagent_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("#{}", truncate_prefix_raw(perm.session_id.trim(), 8)));
    Some(format!("Subagent: {name}"))
}

fn permission_view_subagent_target(
    perm: &PendingPermissionInfo,
    chat_view_mode: &ChatViewMode,
) -> Option<(String, String)> {
    let parent_id = perm
        .parent_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let sub_id = perm.session_id.trim();
    if sub_id.is_empty() {
        return None;
    }
    if matches!(
        chat_view_mode,
        ChatViewMode::Subagent { subagent_id, .. } if subagent_id == sub_id
    ) {
        return None;
    }
    Some((parent_id.to_string(), sub_id.to_string()))
}

/// Splits a repository-relative path into `(directory_prefix_with_slash, filename)`.
pub fn split_diff_path(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(idx) => {
            let split_at = idx + 1;
            (&path[..split_at], &path[split_at..])
        }
        None => ("", path),
    }
}

/// Returns the English display label for a session lifecycle state.
pub fn lifecycle_label(state: Option<SessionLifecycleState>) -> &'static str {
    match state {
        Some(SessionLifecycleState::Active) => "Active",
        Some(SessionLifecycleState::OnHold) => "On Hold",
        Some(SessionLifecycleState::Complete) => "Complete",
        Some(SessionLifecycleState::Dropped) => "Dropped",
        None => "State",
    }
}

/// Formats a compact one-line `[Tool] <tool_name>` summary with UTF-8 char-safe arg truncation.
pub fn tool_summary_text(tool_name: &str, tool_args: &str) -> String {
    let name = tool_name.trim();
    let display_name = if name.is_empty() { "tool" } else { name };
    let compact_args = truncate_chars(tool_args, TOOL_SUMMARY_MAX_CHARS);
    if compact_args.is_empty() {
        format!("[Tool] {display_name}")
    } else {
        format!("[Tool] {display_name} — {compact_args}")
    }
}

/// Returns an English disabled reason hint for the Composer, or `None` when input is editable.
pub fn composer_disabled_hint(eligibility: &ComposerEligibility) -> Option<&'static str> {
    match eligibility {
        ComposerEligibility::Enabled | ComposerEligibility::QueueWhileBusy => None,
        ComposerEligibility::DisabledNonAntigravity => {
            Some("Direct messaging is only supported for Antigravity sessions.")
        }
        ComposerEligibility::DisabledWorkflowLocked => {
            Some("A workflow step is running on this session — pause it before sending manually.")
        }
        ComposerEligibility::DisabledNoWorkspacePath => {
            Some("No valid workspace path to send a message.")
        }
        ComposerEligibility::DisabledCreatingSession => {
            Some("Creating a new Antigravity session...")
        }
    }
}

/// Returns the English placeholder text for the Composer input based on its eligibility.
pub fn composer_placeholder_for_eligibility(eligibility: &ComposerEligibility) -> &'static str {
    match eligibility {
        ComposerEligibility::Enabled => {
            "Message Antigravity... (Enter to send, Shift+Enter for newline)"
        }
        ComposerEligibility::QueueWhileBusy => {
            "Session is running — type a message to queue it next..."
        }
        other => composer_disabled_hint(other).unwrap_or(""),
    }
}

/// Formats the Column 3 header subtitle for a new Antigravity session draft.
pub fn new_session_header_subtitle(draft: &NewSessionDraft) -> String {
    let project = draft.project_name.trim();
    let path = draft.workspace_path.trim();
    match (project.is_empty(), path.is_empty()) {
        (false, false) => format!("{project} · {path}"),
        (false, true) => project.to_string(),
        (true, false) => path.to_string(),
        (true, true) => "Antigravity".to_string(),
    }
}

/// Returns whether `agent` accepts raster image attachments (all except Cline).
fn agent_supports_images(agent: &AgentType) -> bool {
    *agent != AgentType::Cline
}

/// Returns whether the model picker is locked for `agent` (all 6 supported agents are unlocked).
fn agent_model_locked(agent: &AgentType) -> bool {
    matches!(agent, AgentType::Other(_))
}

/// Returns the default read-only model label for an app-managed agent.
fn agent_default_model_label(agent: &AgentType) -> String {
    format!("Default {}", agent.display_name())
}

fn composer_placeholder(
    draft_agent: Option<AgentType>,
    active_session_agent: Option<AgentType>,
    eligibility: &ComposerEligibility,
) -> String {
    if *eligibility != ComposerEligibility::Enabled {
        return composer_placeholder_for_eligibility(eligibility).to_string();
    }
    if let Some(agent) = draft_agent {
        format!(
            "Prompt for new {} session... (Enter to send, Shift+Enter for newline)",
            agent.display_name()
        )
    } else if let Some(agent) = active_session_agent {
        format!(
            "Message {}... (Enter to send, Shift+Enter for newline)",
            agent.display_name()
        )
    } else {
        composer_placeholder_for_eligibility(eligibility).to_string()
    }
}

/// Visual variant for the Go-style composer stop/running button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComposerStopButtonVariant {
    /// Session is running with no draft (or locked): accent tint + spinning ring.
    Primary,
    /// Session is running and user has a draft: subtle accent tint + softer spinning ring.
    Secondary,
    /// Session is waiting for permission approval: amber tint, no spinning ring.
    Warn,
}

/// Resolved composer footer action buttons matching Go's `SessionChatPane`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ComposerActionLayout {
    pub show_send: bool,
    pub send_enabled: bool,
    pub send_dimmed: bool,
    pub stop_variant: Option<ComposerStopButtonVariant>,
}

/// Resolves whether the composer shows the send button, the stop/running button, or both.
pub(crate) fn resolve_composer_action_layout(
    eligibility: ComposerEligibility,
    active_local_turn: bool,
    is_waiting_permission: bool,
    has_draft: bool,
    has_attach: bool,
    attach_send_enabled: bool,
) -> ComposerActionLayout {
    let can_stop = eligibility == ComposerEligibility::QueueWhileBusy || active_local_turn;
    if can_stop {
        let can_queue_draft = eligibility == ComposerEligibility::QueueWhileBusy && has_draft;
        let stop_variant = if is_waiting_permission {
            ComposerStopButtonVariant::Warn
        } else if can_queue_draft {
            ComposerStopButtonVariant::Secondary
        } else {
            ComposerStopButtonVariant::Primary
        };
        let send_enabled = if has_attach {
            attach_send_enabled
        } else {
            true
        };
        return ComposerActionLayout {
            show_send: can_queue_draft,
            send_enabled,
            send_dimmed: false,
            stop_variant: Some(stop_variant),
        };
    }

    let send_enabled =
        eligibility == ComposerEligibility::Enabled && (!has_attach || attach_send_enabled);
    ComposerActionLayout {
        show_send: true,
        send_enabled,
        send_dimmed: send_enabled && !has_draft,
        stop_variant: None,
    }
}

/// Minimum chat pane width (px) required to display the inline
/// `"Enter to send · ⇧Enter for newline"` footer hint without crowding toolbar controls.
pub(crate) const COMPOSER_SEND_HINT_MIN_CHAT_WIDTH: f32 = 560.0;

/// Returns `true` when the composer footer has enough horizontal room to show
/// the inline send hint without colliding with the left toolbar.
pub(crate) fn should_show_composer_send_hint(
    show_send_hint: bool,
    available_chat_width: f32,
) -> bool {
    if !show_send_hint {
        return false;
    }
    if !available_chat_width.is_finite() || available_chat_width <= 0.0 {
        return true;
    }
    available_chat_width >= COMPOSER_SEND_HINT_MIN_CHAT_WIDTH
}

/// Computes a safe floating popover width for composer pickers so they never overflow
/// narrow windows or split chat panes.
pub(crate) fn clamp_composer_popover_width(
    desired_width: f32,
    anchor_left_offset: f32,
    available_chat_width: f32,
) -> f32 {
    if !available_chat_width.is_finite() || available_chat_width <= 0.0 {
        return desired_width;
    }
    // Outer bar px(20)*2 + inner card px(12)*2 + right safety gutter (16px).
    let max_fit = (available_chat_width - 80.0 - anchor_left_offset.max(0.0)).max(200.0);
    desired_width.min(max_fit)
}

/// Returns `true` when deferred composer popovers may paint without covering
/// an active modal, lightbox, or root-level floating overlay.
pub(crate) fn should_render_composer_popovers(
    active_modal_open: bool,
    image_lightbox_open: bool,
    sidebar_popover_open: bool,
    session_context_menu_open: bool,
    header_popover_visible: bool,
) -> bool {
    !(active_modal_open
        || image_lightbox_open
        || sidebar_popover_open
        || session_context_menu_open
        || header_popover_visible)
}

/// Returns `true` when the Composer Send button can dispatch an attached workflow run.
pub(crate) fn composer_attach_send_enabled(
    eligibility: ComposerEligibility,
    attach_enabled: bool,
    offline_unavailable: bool,
    submit_in_flight: bool,
) -> bool {
    can_send_with_attach(eligibility) && attach_enabled && !offline_unavailable && !submit_in_flight
}

/// Validates attach submit eligibility, resolves target context, and builds a [`StartRunInput`].
/// `composer_attachments` are the ready Composer chips merged into the run payload
/// (Step 0 in `Append` mode, first `agent_prompt` step in `TemplateVars` mode).
pub(crate) fn prepare_attach_start_run(
    state: &WorkspaceState,
    prompt: &str,
    composer_attachments: &[PromptAttachment],
) -> Result<StartRunInput, String> {
    let eligibility = state.composer_eligibility();
    if !can_send_with_attach(eligibility) {
        return Err(composer_disabled_hint(&eligibility)
            .unwrap_or("Không thể gửi workflow trong trạng thái hiện tại.")
            .to_string());
    }
    if state.new_session_draft.is_none()
        && state
            .selected_session_id
            .as_deref()
            .is_some_and(|sid| state.has_active_workflow_for_session(sid))
    {
        return Err("Phiên đang gắn với một workflow khác.".to_string());
    }
    let Some(attach) = state.workflows.attach.as_ref() else {
        return Err("Chưa gắn chuỗi bước workflow.".to_string());
    };
    let Some(target) = state.attach_run_target() else {
        return Err("Chưa chọn phiên để gắn workflow.".to_string());
    };
    attach.build_start_run_input(prompt, &target, composer_attachments)
}

fn collect_skill_workspace_paths(state: &WorkspaceState) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    let mut push_unique = |raw: &str| {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            paths.push(PathBuf::from(trimmed));
        }
    };

    for project in &state.snapshot.projects {
        push_unique(&project.path);
    }
    for session in &state.snapshot.sessions {
        push_unique(&session.workspace_path);
    }
    for session in state.synthetic_sessions.values() {
        push_unique(&session.workspace_path);
    }
    if let Some(draft) = &state.new_session_draft {
        push_unique(&draft.workspace_path);
    }
    paths
}

pub(crate) fn find_session_workspace_path(
    state: &WorkspaceState,
    session_id: &str,
) -> Option<String> {
    state
        .snapshot
        .sessions
        .iter()
        .find(|sess| sess.id == session_id)
        .or_else(|| state.synthetic_sessions.get(session_id))
        .map(|sess| sess.workspace_path.trim().to_string())
        .filter(|ws| !ws.is_empty())
}

fn capture_session_prompt_model(state: &WorkspaceState, session_id: &str) -> Option<String> {
    state
        .selected_model_by_session
        .get(session_id)
        .cloned()
        .or_else(|| state.effective_model_for_active())
}

fn resolve_manual_prompt_dispatch_target(
    state: &WorkspaceState,
    session_id: &str,
    captured_model: Option<String>,
) -> Option<(String, Option<String>)> {
    let workspace_path = find_session_workspace_path(state, session_id)?;
    Some((workspace_path, captured_model))
}

fn collapse_whitespace_single_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Minimum interval between streaming tail `ListState::splice` repaints (~30fps)
/// so rapid token bursts render smoothly without thrashing GPUI layout.
const STREAM_UI_FLUSH_INTERVAL: Duration = Duration::from_millis(33);

/// Coalesces consecutive [`AcpEvent::Update`] items sharing `(session_id, kind)`
/// while preserving strict ordering around all non-Update events.
fn coalesce_acp_events(events: Vec<AcpEvent>) -> Vec<AcpEvent> {
    let mut out: Vec<AcpEvent> = Vec::with_capacity(events.len());
    for ev in events {
        if let AcpEvent::Update {
            session_id,
            kind,
            text,
            tool,
        } = ev
        {
            if let Some(AcpEvent::Update {
                session_id: prev_sid,
                kind: prev_kind,
                text: prev_text,
                tool: prev_tool,
            }) = out.last_mut()
                && *prev_sid == session_id
                && *prev_kind == kind
            {
                match kind {
                    AcpUpdateKind::AgentMessageChunk | AcpUpdateKind::AgentThoughtChunk
                        if prev_tool.is_none() && tool.is_none() =>
                    {
                        prev_text.push_str(&text);
                        continue;
                    }
                    AcpUpdateKind::ToolActivity => {
                        let same_id_output_append = matches!(
                            (prev_tool.as_ref(), tool.as_ref()),
                            (Some(pt), Some(nt))
                                if !pt.tool_call_id.trim().is_empty()
                                    && pt.tool_call_id == nt.tool_call_id
                                    && pt.output_append
                                    && nt.output_append
                                    && pt.status == nt.status
                                    && nt.title.trim().is_empty()
                                    && nt.args.is_empty()
                        );
                        if same_id_output_append
                            && let (Some(pt), Some(nt)) = (prev_tool.as_mut(), tool.as_ref())
                        {
                            pt.output.push_str(&nt.output);
                            if !text.trim().is_empty() {
                                *prev_text = text;
                            }
                            continue;
                        }
                        if prev_tool.is_none() && tool.is_none() && *prev_text == text {
                            continue;
                        }
                    }
                    AcpUpdateKind::OtherSummary => {
                        if !text.is_empty() {
                            *prev_text = text;
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            out.push(AcpEvent::Update {
                session_id,
                kind,
                text,
                tool,
            });
        } else {
            out.push(ev);
        }
    }
    out
}

struct ChatRowDiffSnap<'a> {
    msgs: &'a [ChatMessage],
    subagents: &'a [SubagentInfo],
    stopping_ids: &'a HashSet<String>,
    split_sub_ids: &'a HashSet<String>,
}

fn find_subagent_by_id<'a>(subagents: &'a [SubagentInfo], id: &str) -> Option<&'a SubagentInfo> {
    let norm = normalize_subagent_id(id);
    if norm.is_empty() {
        return None;
    }
    subagents
        .iter()
        .find(|sub| normalize_subagent_id(&sub.id) == norm)
}

fn set_contains_subagent_id(set: &HashSet<String>, id: &str) -> bool {
    if set.is_empty() {
        return false;
    }
    let norm = normalize_subagent_id(id);
    !norm.is_empty()
        && (set.contains(id)
            || set.contains(&norm)
            || set.iter().any(|item| normalize_subagent_id(item) == norm))
}

fn subagent_entry_unchanged(
    id: &str,
    prev: &ChatRowDiffSnap<'_>,
    next: &ChatRowDiffSnap<'_>,
) -> bool {
    find_subagent_by_id(prev.subagents, id) == find_subagent_by_id(next.subagents, id)
        && set_contains_subagent_id(prev.stopping_ids, id)
            == set_contains_subagent_id(next.stopping_ids, id)
        && set_contains_subagent_id(prev.split_sub_ids, id)
            == set_contains_subagent_id(next.split_sub_ids, id)
}

fn chat_row_unchanged(
    row: &ChatRow,
    prev: &ChatRowDiffSnap<'_>,
    next: &ChatRowDiffSnap<'_>,
) -> bool {
    match row {
        ChatRow::LoadMore { .. } | ChatRow::BranchDivider => true,
        ChatRow::Message { message_index } => {
            prev.msgs.get(*message_index) == next.msgs.get(*message_index)
        }
        ChatRow::ToolGroup { message_indices } => message_indices
            .iter()
            .all(|idx| prev.msgs.get(*idx) == next.msgs.get(*idx)),
        ChatRow::SubagentGroup { entries } => entries
            .iter()
            .all(|entry| subagent_entry_unchanged(&entry.id, prev, next)),
        ChatRow::SubagentsFallback { subagent_ids } => subagent_ids
            .iter()
            .all(|id| subagent_entry_unchanged(id, prev, next)),
        // StreamingTurn's user-bubble visibility depends on whether the persisted
        // message list changed, so splice it whenever the message count changed.
        ChatRow::StreamingTurn => prev.msgs.len() == next.msgs.len(),
    }
}

/// Builds a bottom-anchored `ListState` shared by both the live chat stream and
/// the optimistic new-session draft preview so submitting a prompt stays
/// anchored at the bottom when `AcpEvent::SessionCreated` transitions from
/// draft mode to the real session list.
fn new_chat_stream_list(item_count: usize) -> ListState {
    ListState::new(item_count, ListAlignment::Bottom, px(320.0))
}

/// Computes the minimal suffix `(range_in_prev, replacement_count)` to pass to
/// `ListState::splice` when staying on the same session across a reload, or
/// `None` when every rendered row and its backing message/subagent data are identical.
fn compute_chat_list_splice(
    prev_rows: &[ChatRow],
    prev: &ChatRowDiffSnap<'_>,
    next_rows: &[ChatRow],
    next: &ChatRowDiffSnap<'_>,
) -> Option<(Range<usize>, usize)> {
    let min_len = prev_rows.len().min(next_rows.len());
    let mut prefix = 0usize;
    while prefix < min_len
        && prev_rows[prefix] == next_rows[prefix]
        && chat_row_unchanged(&prev_rows[prefix], prev, next)
    {
        prefix = prefix.saturating_add(1);
    }
    if prefix == prev_rows.len() && prefix == next_rows.len() {
        return None;
    }
    Some((
        prefix..prev_rows.len(),
        next_rows.len().saturating_sub(prefix),
    ))
}

fn should_reset_chat_after_reload(
    prev_selected_id: Option<&str>,
    current_selected_id: Option<&str>,
    prev_chat_rows: &[ChatRow],
    next_chat_rows: &[ChatRow],
) -> bool {
    prev_selected_id != current_selected_id || prev_chat_rows != next_chat_rows
}

fn should_load_diff_summary_for_mode(chat_view_mode: &ChatViewMode, is_draft: bool) -> bool {
    matches!(chat_view_mode, ChatViewMode::Diff | ChatViewMode::Chat) && !is_draft
}

fn should_refresh_diff_after_acp_event(
    chat_view_mode: &ChatViewMode,
    prev_selected_id: Option<&str>,
    current_selected_id: Option<&str>,
    completed_session_id: Option<&str>,
) -> bool {
    if !matches!(chat_view_mode, ChatViewMode::Diff | ChatViewMode::Chat) {
        return false;
    }
    let active_turn_completed =
        completed_session_id.is_some() && completed_session_id == current_selected_id;
    active_turn_completed || prev_selected_id != current_selected_id
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RootEscapeAction {
    Ignore,
    CloseModal,
    CancelInlineRename,
    CloseHeaderPopover,
    CloseSubagent,
    None,
}

fn should_handle_root_escape(focused_composing: bool) -> bool {
    !focused_composing
}

fn resolve_root_escape_action(
    focused_composing: bool,
    active_modal: &ActiveModal,
    has_inline_rename: bool,
    active_header_popover: ActiveHeaderPopover,
    chat_view_mode: &ChatViewMode,
) -> RootEscapeAction {
    if !should_handle_root_escape(focused_composing) {
        return RootEscapeAction::Ignore;
    }
    if *active_modal != ActiveModal::None {
        RootEscapeAction::CloseModal
    } else if has_inline_rename {
        RootEscapeAction::CancelInlineRename
    } else if active_header_popover != ActiveHeaderPopover::None {
        RootEscapeAction::CloseHeaderPopover
    } else if matches!(chat_view_mode, ChatViewMode::Subagent { .. }) {
        RootEscapeAction::CloseSubagent
    } else {
        RootEscapeAction::None
    }
}

fn should_refresh_diff_after_metadata_mutation(
    chat_view_mode: &ChatViewMode,
    is_draft: bool,
    prev_selected_id: Option<&str>,
    current_selected_id: Option<&str>,
    invalidated_session_id: Option<&str>,
) -> bool {
    if !matches!(chat_view_mode, ChatViewMode::Diff | ChatViewMode::Chat) || is_draft {
        return false;
    }
    let selection_changed = prev_selected_id != current_selected_id;
    let active_session_invalidated =
        invalidated_session_id.is_some() && invalidated_session_id == current_selected_id;
    selection_changed || active_session_invalidated
}

pub(crate) fn truncate_chars(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut out = String::with_capacity(max_chars.min(raw.len()));
    let mut count = 0usize;
    let mut truncated = false;

    for word in raw.split_whitespace() {
        if count > 0 {
            if count == max_chars {
                truncated = true;
                break;
            }
            out.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count == max_chars {
                truncated = true;
                break;
            }
            out.push(ch);
            count += 1;
        }
        if truncated {
            break;
        }
    }

    if truncated {
        out.push('…');
    }
    out
}

pub(crate) fn rgb_alpha(hex_rgb: u32, alpha: u8) -> Rgba {
    rgba((hex_rgb << 8) | u32::from(alpha))
}

pub(crate) fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[allow(dead_code)]
pub(crate) fn session_subtitle(session: &Session) -> String {
    let mut parts = Vec::new();
    let project = session.project_name.trim();
    if !project.is_empty() {
        parts.push(project);
    }
    parts.push(session.agent_type.display_name());
    let model = session.model.trim();
    if !model.is_empty() {
        parts.push(model);
    }
    parts.join(" · ")
}

pub(crate) fn role_display_name(role: &str) -> &str {
    match role.trim().to_ascii_lowercase().as_str() {
        "user" => "You",
        "assistant" => "Assistant",
        "system" => "System",
        other if !other.is_empty() => role.trim(),
        _ => "Message",
    }
}

pub(crate) fn attachment_display_name(att: &PromptAttachment) -> &str {
    let name = att.name.trim();
    if !name.is_empty() {
        return name;
    }
    let rel_path = att.rel_path.trim();
    if !rel_path.is_empty() {
        return rel_path;
    }
    "attachment"
}

/// Maps the active composer surface (new-session draft variants or the selected
/// session) to its [`ComposerDraftContext`] for attachment chip isolation.
fn composer_draft_context(state: &WorkspaceState) -> Option<ComposerDraftContext<'_>> {
    if let Some(draft) = &state.new_session_draft {
        if let Some(src) = draft.branch_source.as_ref() {
            return Some(ComposerDraftContext::Branch {
                session_id: &src.session_id,
                step_index: src.step_index,
            });
        }
        if let Some(parent_id) = draft.parent_session_id.as_deref() {
            return Some(ComposerDraftContext::SubSession {
                parent_session_id: parent_id,
            });
        }
        return Some(ComposerDraftContext::New);
    }
    state
        .selected_session_id
        .as_deref()
        .map(|session_id| ComposerDraftContext::Session { session_id })
}

/// Workspace path used to resolve `workspace`-kind attachments for the active
/// composer surface (draft workspace or the selected session's workspace).
pub(crate) fn composer_workspace_path(state: &WorkspaceState) -> Option<String> {
    if let Some(draft) = &state.new_session_draft {
        let ws = draft.workspace_path.trim();
        return (!ws.is_empty()).then(|| ws.to_string());
    }
    state
        .selected_session_id
        .as_deref()
        .and_then(|sid| find_session_workspace_path(state, sid))
        .filter(|ws| !ws.is_empty())
}

/// Draft-attachment storage key for the active composer surface.
fn current_attachment_draft_key(state: &WorkspaceState) -> Option<String> {
    composer_draft_context(state).map(|ctx| AttachmentUiState::draft_key_for_context(&ctx))
}

/// Clones the composer attachment chips for the active draft key.
pub(crate) fn composer_attachment_items_for_state(
    state: &WorkspaceState,
) -> Vec<ComposerAttachmentItem> {
    composer_attachment_items(state)
}

fn composer_attachment_items(state: &WorkspaceState) -> Vec<ComposerAttachmentItem> {
    let Some(key) = current_attachment_draft_key(state) else {
        return Vec::new();
    };
    state.attachments.items_for_key(&key).to_vec()
}

/// `PromptAttachment`s in `Ready` state, ready for submit/dispatch.
pub(crate) fn ready_prompt_attachments(items: &[ComposerAttachmentItem]) -> Vec<PromptAttachment> {
    items
        .iter()
        .filter(|item| item.status == ComposerAttachmentStatus::Ready)
        .filter_map(|item| item.attachment.clone())
        .collect()
}

/// Builds a composer chip from an already-resolved [`PromptAttachment`] (used
/// when merging queued-prompt attachments back into the composer draft).
fn composer_item_from_prompt_attachment(att: &PromptAttachment) -> ComposerAttachmentItem {
    ComposerAttachmentItem {
        client_id: 0,
        status: ComposerAttachmentStatus::Ready,
        attachment: Some(att.clone()),
        local_path: None,
        error_message: None,
        name: attachment_display_name(att).to_string(),
        is_image: att.is_image,
        size_bytes: att.size_bytes,
    }
}

/// `true` when an attachment failure is permanent for the offending prompt —
/// queued prompts hitting these are dropped instead of requeued forever.
fn is_permanent_attachment_error(err: &AttachmentError) -> bool {
    matches!(
        err,
        AttachmentError::NotFound { .. }
            | AttachmentError::Forbidden { .. }
            | AttachmentError::Invalid { .. }
            | AttachmentError::TooLarge { .. }
            | AttachmentError::Conflict { .. }
    )
}

/// Upload attachment IDs carried by `removed` that are no longer referenced by
/// any composer draft chip or remaining queued prompt — safe to delete as Draft.
fn unreferenced_draft_upload_ids(
    attachments: &AttachmentUiState,
    queued_prompts: &HashMap<String, VecDeque<QueuedPrompt>>,
    removed: &[PromptAttachment],
) -> Vec<String> {
    let still_referenced = attachments.collect_protected_upload_ids(
        queued_prompts
            .values()
            .flat_map(|queue| queue.iter())
            .flat_map(|prompt| prompt.attachments.iter()),
    );
    let mut ids: Vec<String> = removed
        .iter()
        .filter(|att| att.kind == ATTACHMENT_KIND_UPLOAD)
        .map(|att| att.id.trim().to_string())
        .filter(|id| !id.is_empty() && !still_referenced.contains(id))
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Resolves a raster-image attachment to a verified local path for thumbnails
/// and the lightbox. Uploads check `state.db` then the read-only `hub.db`
/// fallback with attachments-dir containment; workspace files go through the
/// symlink-safe workspace resolver. Returns `None` for non-images or when the
/// file cannot be verified.
fn resolve_local_image_path(
    store_opt: Option<&SettingsStore>,
    hub_db: Option<&Path>,
    workspace_path: Option<&str>,
    att: &PromptAttachment,
    allowed_roots: Option<&[PathBuf]>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    if !att.is_image {
        return None;
    }
    match att.kind.as_str() {
        ATTACHMENT_KIND_UPLOAD => {
            let id = att.id.trim();
            if id.is_empty() {
                return None;
            }
            let hub = hub_db?;
            let (rec, attachments_dir) =
                get_attachment_record_with_hub_fallback(store_opt, hub, id).ok()??;
            let base = std::fs::canonicalize(&attachments_dir).ok()?;
            let disk = std::fs::canonicalize(&rec.disk_path).ok()?;
            if disk == base || !disk.starts_with(&base) {
                return None;
            }
            std::fs::metadata(&disk).ok()?.is_file().then_some(disk)
        }
        ATTACHMENT_KIND_WORKSPACE => {
            let ws = workspace_path?.trim();
            if ws.is_empty() {
                return None;
            }
            let root = validate_attachment_workspace_root(ws, allowed_roots, home_dir).ok()?;
            let (_cleaned, _resolved_rel, abs_path, metadata) =
                resolve_workspace_regular_file(&root, &att.rel_path, home_dir).ok()?;
            metadata.is_file().then_some(abs_path)
        }
        _ => None,
    }
}

/// Registers upload attachment IDs as protected against the orphan sweeper for
/// the duration of an in-flight session creation (mirrors `routes.rs`).
fn protect_upload_ids_for_create(
    handle: Option<&EmbeddedServerHandle>,
    resolved: &[ResolvedPromptAttachment],
) -> Vec<String> {
    let ids: Vec<String> = resolved
        .iter()
        .filter(|item| item.attachment.kind == ATTACHMENT_KIND_UPLOAD)
        .map(|item| item.attachment.id.clone())
        .collect();
    if ids.is_empty() {
        return ids;
    }
    if let Some(handle) = handle {
        match handle.protected_attachment_ids().write() {
            Ok(mut guard) => {
                for id in &ids {
                    guard.insert(id.clone());
                }
            }
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                for id in &ids {
                    guard.insert(id.clone());
                }
            }
        }
    }
    ids
}

/// Removes IDs previously registered by [`protect_upload_ids_for_create`].
fn unprotect_upload_ids_for_create(handle: Option<&EmbeddedServerHandle>, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    if let Some(handle) = handle {
        match handle.protected_attachment_ids().write() {
            Ok(mut guard) => {
                for id in ids {
                    guard.remove(id);
                }
            }
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                for id in ids {
                    guard.remove(id);
                }
            }
        }
    }
}

/// Wraps `base` (if any) in a [`SessionCreatedCallback`] that binds resolved
/// upload attachments to the new session and records a
/// [`MessageAttachmentBinding`] for transcript rehydration — the desktop
/// counterpart of `routes.rs::with_attachment_session_binding`.
fn with_attachment_session_binding(
    base: Option<SessionCreatedCallback>,
    store: Option<Arc<SettingsStore>>,
    resolved: Vec<ResolvedPromptAttachment>,
    clean_content: String,
    dispatched_content: String,
    server_handle: Option<Arc<EmbeddedServerHandle>>,
) -> Option<SessionCreatedCallback> {
    if resolved.is_empty() {
        return base;
    }
    let Some(store) = store else {
        return base;
    };
    let upload_ids: Vec<String> = resolved
        .iter()
        .filter(|item| item.attachment.kind == ATTACHMENT_KIND_UPLOAD)
        .map(|item| item.attachment.id.clone())
        .collect();
    let binding_attachments: Vec<PromptAttachment> = resolved
        .iter()
        .map(|item| item.attachment.clone())
        .collect();
    Some(Box::new(move |new_sid: &str| {
        if let Some(base_cb) = base {
            base_cb(new_sid);
        }
        if !upload_ids.is_empty()
            && let Err(err) = bind_attachments_to_session(&store, new_sid, &upload_ids)
        {
            eprintln!(
                "[agent-desk] warning: failed to bind attachments for session {new_sid}: {err}"
            );
        }
        let binding = MessageAttachmentBinding {
            session_id: new_sid.to_string(),
            clean_content: clean_content.clone(),
            dispatched_content: dispatched_content.clone(),
            baseline_user_count: 0,
            attachments: binding_attachments.clone(),
            created_at_ms: now_epoch_ms(),
            ..Default::default()
        };
        if let Err(err) = record_message_attachment_binding(&store, binding) {
            eprintln!(
                "[agent-desk] warning: failed to record attachment binding for session {new_sid}: {err}"
            );
        }
        if let Some(handle) = server_handle.as_ref() {
            handle.broadcast_resync();
        }
    }))
}

pub(crate) fn header_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    p: &'static theme::ThemeTokens,
) -> Stateful<Div> {
    let bg = if active {
        p.btn_primary_bg
    } else {
        p.bg_raised
    };
    let hover_bg = if active {
        p.btn_primary_hover
    } else {
        p.bg_hover
    };
    let text_color = if active {
        p.btn_primary_ink
    } else {
        p.text_secondary
    };

    div()
        .id(id)
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(if active {
            p.btn_primary_bg
        } else {
            p.border_hairline
        })
        .bg(bg)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(text_color)
        .flex_shrink_0()
        .child(label.into())
}

pub(crate) fn chat_empty_state_text(load_error: Option<&str>) -> &'static str {
    if load_error.is_some_and(|err| err.starts_with(MSG_LOAD_ERR_PREFIX)) {
        "Failed to load message history."
    } else {
        "No messages in this session yet."
    }
}

fn format_warnings_summary(warnings: &[String]) -> Option<String> {
    if warnings.is_empty() {
        return None;
    }
    let shown = warnings.len().min(MAX_DISPLAYED_WARNINGS);
    let joined = warnings[..shown].join(" • ");
    let extra = warnings.len().saturating_sub(shown);
    if extra > 0 {
        Some(format!("{joined} (+{extra} cảnh báo khác)"))
    } else {
        Some(joined)
    }
}

fn ensure_active_session_messages_in(
    paths: &WorkspacePaths,
    store: Option<&SettingsStore>,
    state: &mut WorkspaceState,
) {
    // Clear any prior per-session message error before loading or switching to a cached session.
    if state
        .load_error
        .as_deref()
        .is_some_and(|err| err.starts_with(MSG_LOAD_ERR_PREFIX))
    {
        state.load_error = None;
    }

    let Some(session) = state.active_session().cloned() else {
        return;
    };
    if state.messages_by_session.contains_key(&session.id) {
        return;
    }
    match load_session_messages_with_store(paths, &session, store) {
        Ok(messages) => {
            state.set_messages(session.id, messages);
        }
        Err(err) => {
            state.load_error = Some(format!("{MSG_LOAD_ERR_PREFIX} {err}"));
        }
    }
}

fn hydrate_created_session_in(
    paths: &WorkspacePaths,
    store: Option<&SettingsStore>,
    state: &mut WorkspaceState,
    created_sid: &str,
) {
    let was_selected = state.selected_session_id.as_deref() == Some(created_sid);
    if let Some(store) = store
        && let Ok((overrides, _warnings)) = read_state_overrides(store)
    {
        state.apply_state_overrides_to_synthetics(&overrides);
    }

    if let Some(created_sess) = state
        .snapshot
        .sessions
        .iter()
        .find(|sess| sess.id == created_sid)
        .cloned()
    {
        if was_selected {
            state.selected_session_id = Some(created_sid.to_string());
            let parent_id = created_sess.parent_session_id.trim();
            if !parent_id.is_empty() {
                state.collapsed_parent_ids.remove(parent_id);
            }
        }
        if let Ok(msgs) = load_session_messages_with_store(paths, &created_sess, store)
            && !msgs.is_empty()
        {
            state.set_messages(created_sid.to_string(), msgs);
        }
    }
}

pub(crate) fn group_usage_counts(state: &WorkspaceState) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut seen_sessions: HashSet<&str> = HashSet::new();

    for session in state
        .synthetic_sessions
        .values()
        .chain(state.snapshot.sessions.iter())
    {
        if !seen_sessions.insert(session.id.as_str()) {
            continue;
        }
        if !session.parent_session_id.trim().is_empty() {
            continue;
        }
        let gid = session.group_id.trim();
        if gid.is_empty() {
            continue;
        }
        let count = counts.entry(gid.to_string()).or_insert(0);
        *count = count.saturating_add(1);
    }

    counts
}

pub(crate) fn branch_preview_snippet(msg: &ChatMessage) -> String {
    let clean_content = strip_nested_handoff_blocks(&msg.content);
    let raw = if !clean_content.trim().is_empty() {
        clean_content
    } else if !msg.tool_name.trim().is_empty() {
        tool_summary_text(&msg.tool_name, &msg.tool_args)
    } else if !msg.thinking.trim().is_empty() {
        msg.thinking.trim().to_string()
    } else if let Some(att) = msg.attachments.first() {
        format!("[file] {}", attachment_display_name(att))
    } else {
        String::new()
    };

    let compact = truncate_chars(&raw, BRANCH_PREVIEW_MAX_CHARS);
    if compact.is_empty() {
        "(empty message)".to_string()
    } else {
        compact
    }
}

pub(crate) fn branch_origin_banner_text(origin: &SessionBranchOrigin) -> String {
    let source_title = if !origin.source_session_title.trim().is_empty() {
        origin.source_session_title.trim()
    } else if !origin.source_session_id.trim().is_empty() {
        origin.source_session_id.trim()
    } else {
        "source session"
    };
    let msg_noun = if origin.snapshot_count == 1 {
        "message"
    } else {
        "messages"
    };
    format!(
        "Branched from {} (step #{}, {} {msg_noun})",
        source_title, origin.source_step_index, origin.snapshot_count
    )
}

fn label_usage_counts(state: &WorkspaceState) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut seen_sessions: HashSet<&str> = HashSet::new();

    for session in state
        .synthetic_sessions
        .values()
        .chain(state.snapshot.sessions.iter())
    {
        if !seen_sessions.insert(session.id.as_str()) {
            continue;
        }
        let mut seen_labels: HashSet<&str> = HashSet::new();
        for label_id in &session.label_ids {
            if seen_labels.insert(label_id.as_str()) {
                let count = counts.entry(label_id.clone()).or_insert(0);
                *count = count.saturating_add(1);
            }
        }
    }

    counts
}

pub(crate) fn format_metadata_error(err: &MetadataError) -> String {
    match err.code() {
        Some("session_active") => {
            "Phiên đang chạy hoặc chờ duyệt — vui lòng đợi hoàn tất hoặc dừng phiên trước."
                .to_string()
        }
        Some("session_has_queue") => {
            "Phiên vẫn còn tin nhắn trong hàng chờ — hãy gửi hết hoặc xóa hàng chờ trước."
                .to_string()
        }
        Some("session_in_workflow") => {
            "Phiên đang gắn với workflow chưa kết thúc — hãy hoàn tất hoặc hủy workflow trước."
                .to_string()
        }
        Some("session_locked_by_workflow") => {
            "Workflow đang chạy bước trên phiên này — hãy Tạm dừng workflow trước khi gửi tin nhắn tay."
                .to_string()
        }
        Some("duplicate_label") => "Tên nhãn này đã tồn tại.".to_string(),
        Some("label_not_found") => "Không tìm thấy nhãn này (có thể đã bị xóa).".to_string(),
        Some("too_many_labels") => {
            format!("Mỗi phiên chỉ được gắn tối đa {MAX_LABELS_PER_SESSION} nhãn.")
        }
        Some("unknown_label") => "Nhãn được chọn không còn tồn tại.".to_string(),
        Some("invalid_title") => {
            "Tiêu đề phiên không hợp lệ (tối đa 200 ký tự, không chứa ký tự rỗng).".to_string()
        }
        Some("invalid_lifecycle") => "Trạng thái vòng đời không hợp lệ.".to_string(),
        Some("invalid_project") => {
            "Thư mục dự án đích không tồn tại hoặc không hợp lệ.".to_string()
        }
        Some("invalid_label") => {
            if err.to_string().to_ascii_lowercase().contains("color") {
                "Màu nhãn không hợp lệ.".to_string()
            } else {
                "Tên nhãn không hợp lệ (1–32 ký tự).".to_string()
            }
        }
        Some("invalid_session_id") => "ID phiên không hợp lệ.".to_string(),
        Some("session_not_found") => "Không tìm thấy phiên làm việc.".to_string(),
        Some("invalid_group") => {
            format!(
                "Tên nhóm không hợp lệ (1–{MAX_GROUP_NAME_CHARS} ký tự, không chứa ký tự rỗng)."
            )
        }
        Some("duplicate_group") => "Tên nhóm này đã tồn tại trong dự án.".to_string(),
        Some("group_not_found") => "Không tìm thấy nhóm này (có thể đã bị xóa).".to_string(),
        Some("project_not_found") => "Không tìm thấy dự án tương ứng.".to_string(),
        Some("session_project_mismatch") => {
            "Phiên không thuộc cùng dự án với nhóm đã chọn.".to_string()
        }
        Some("invalid_session_parent") => {
            "Không thể gắn phiên cha (chỉ hỗ trợ tối đa 1 cấp và không tự tham chiếu).".to_string()
        }
        Some("invalid_branch") => "Thông tin mốc rẽ nhánh không hợp lệ.".to_string(),
        Some("empty_branch_snapshot") => {
            "Không có tin nhắn nguồn nào tại hoặc trước bước đã chọn để rẽ nhánh.".to_string()
        }
        Some("unsupported_agent") => "Chỉ hỗ trợ rẽ nhánh sang phiên Antigravity.".to_string(),
        Some(_) => err.to_string(),
        None => match err {
            MetadataError::Core(core_err) => format!("Không thể lưu thay đổi: {core_err}"),
            _ => err.to_string(),
        },
    }
}

pub(crate) fn is_session_active_for_metadata(state: &WorkspaceState, session_id: &str) -> bool {
    state.is_session_active_for_mutation(session_id)
}

pub(crate) fn session_has_queued_prompts(state: &WorkspaceState, session_id: &str) -> bool {
    state
        .queued_prompts
        .get(session_id)
        .is_some_and(|queue| !queue.is_empty())
}

pub(crate) fn lifecycle_api_value(state: Option<SessionLifecycleState>) -> &'static str {
    match state {
        Some(SessionLifecycleState::Active) => "active",
        Some(SessionLifecycleState::OnHold) => "on_hold",
        Some(SessionLifecycleState::Complete) => "complete",
        Some(SessionLifecycleState::Dropped) => "dropped",
        None => "",
    }
}

fn render_group_pill(name: &str, p: &'static theme::ThemeTokens) -> Div {
    let accent = p.diff_renamed_ink;
    div()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(999.0))
        .border_1()
        .border_color(Rgba { a: 0.38, ..accent })
        .bg(Rgba { a: 0.14, ..accent })
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(accent)
        .child(
            div()
                .w(px(5.0))
                .h(px(5.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(accent),
        )
        .child(name.to_string())
}

pub(crate) fn metadata_error_banner(message: &str, p: &'static theme::ThemeTokens) -> Div {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(p.status_negative_border)
        .bg(p.status_negative_surface)
        .text_xs()
        .text_color(p.status_negative_ink)
        .child(message.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SpotlightModalGeometry {
    top_offset: f32,
    width: f32,
    max_height: f32,
    detail_width: f32,
}

fn spotlight_modal_geometry(viewport_w: f32, viewport_h: f32) -> SpotlightModalGeometry {
    let top_offset = (viewport_h * 0.12).clamp(20.0, 120.0);
    let width = (viewport_w - 32.0).clamp(540.0, 780.0);
    let available_h = (viewport_h - top_offset - 24.0).max(240.0);
    let max_height = available_h.min(viewport_h * 0.74).clamp(300.0, 620.0);
    let detail_width = (width * 0.425).round().clamp(240.0, 332.0);
    SpotlightModalGeometry {
        top_offset,
        width,
        max_height,
        detail_width,
    }
}

fn spotlight_kind_tag(kind: &SpotlightItemKind, is_sub_session: bool) -> &'static str {
    match kind {
        SpotlightItemKind::Session { .. } => {
            if is_sub_session {
                "Sub"
            } else {
                "Session"
            }
        }
        SpotlightItemKind::Project { .. } => "Project",
        SpotlightItemKind::Group { .. } => "Group",
        SpotlightItemKind::Label { .. } => "Label",
        SpotlightItemKind::Action { .. } => "Action",
        SpotlightItemKind::WorkflowTemplate { .. } | SpotlightItemKind::WorkflowRun { .. } => {
            "Workflow"
        }
        SpotlightItemKind::AutomationJob { .. } => "Schedule",
        SpotlightItemKind::Feature { .. } => "Feature",
    }
}

fn spotlight_action_icon(action: SpotlightActionKind) -> crate::icons::IconName {
    use crate::icons::IconName;
    match action {
        SpotlightActionKind::NewSession => IconName::Plus,
        SpotlightActionKind::ReloadWorkspace => IconName::RefreshCw,
        SpotlightActionKind::ToggleSidebar => IconName::PanelLeft,
        SpotlightActionKind::ToggleKeepAwake => IconName::Zap,
        SpotlightActionKind::ToggleGlobalAutoApprove => IconName::ShieldCheck,
        SpotlightActionKind::OpenRemoteAccess => IconName::Smartphone,
        SpotlightActionKind::OpenShortcuts => IconName::Command,
        SpotlightActionKind::OpenProjectManager => IconName::FolderOpen,
        SpotlightActionKind::CleanIdleProjects => IconName::Trash,
        SpotlightActionKind::OpenActiveProjectInEditor => IconName::ExternalLink,
        SpotlightActionKind::OpenActiveProjectInFinder => IconName::FolderOpen,
        SpotlightActionKind::OpenFeatures => IconName::Layers,
        SpotlightActionKind::NewFeature => IconName::Plus,
        SpotlightActionKind::OpenPullRequests | SpotlightActionKind::RefreshPullRequests => {
            IconName::GitPullRequest
        }
        SpotlightActionKind::OpenGitAccounts => IconName::Settings,
        SpotlightActionKind::OpenExtensionsSubagents => IconName::Bot,
        SpotlightActionKind::OpenExtensionsSkills => IconName::Book,
        SpotlightActionKind::OpenExtensionsMcp => IconName::Server,
        SpotlightActionKind::OpenExtensionsScripts => IconName::Terminal,
        SpotlightActionKind::RescanExtensions => IconName::Blocks,
        SpotlightActionKind::ToggleVoiceMode | SpotlightActionKind::ToggleVoiceListening => {
            IconName::Mic
        }
        SpotlightActionKind::OpenVoiceSettings => IconName::Sliders,
        SpotlightActionKind::OpenScripts => IconName::Terminal,
        SpotlightActionKind::StopVoiceSpeaking => IconName::Square,
        SpotlightActionKind::ReplayVoiceAnnouncement => IconName::Volume2,
    }
}

fn spotlight_context_action_icon(id: SpotlightContextActionId) -> crate::icons::IconName {
    use crate::icons::IconName;
    match id {
        SpotlightContextActionId::OpenSession
        | SpotlightContextActionId::FilterProject
        | SpotlightContextActionId::FilterGroup
        | SpotlightContextActionId::FilterLabel
        | SpotlightContextActionId::RunPrimary => IconName::ArrowRight,
        SpotlightContextActionId::OpenInSplit => IconName::Columns2,
        SpotlightContextActionId::SplitDown => IconName::Rows2,
        SpotlightContextActionId::OpenInNewWindow
        | SpotlightContextActionId::OpenProjectInEditor => IconName::ExternalLink,
        SpotlightContextActionId::TogglePin => IconName::Pin,
        SpotlightContextActionId::NewSubSession => IconName::GitBranch,
        SpotlightContextActionId::RenameSession => IconName::Pencil,
        SpotlightContextActionId::DeleteSession => IconName::Trash,
        SpotlightContextActionId::NewSessionInProject
        | SpotlightContextActionId::NewSessionInGroup => IconName::Plus,
        SpotlightContextActionId::ToggleProjectAutoApprove => IconName::ShieldCheck,
    }
}

fn spotlight_kbd(label: &'static str, p: &theme::ThemeTokens) -> Div {
    div()
        .px(px(6.0))
        .py(px(3.0))
        .rounded(px(5.0))
        .border_1()
        .border_color(p.border_strong)
        .bg(p.bg_raised)
        .text_size(px(11.0))
        .line_height(px(11.0))
        .text_color(p.text_secondary)
        .child(label)
}

fn render_spotlight_highlighted_title(title: &str, query: &str, p: &theme::ThemeTokens) -> Div {
    let ranges = compute_highlight_ranges(title, query);
    if ranges.is_empty() {
        return div()
            .truncate()
            .text_size(px(13.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.text_primary)
            .child(title.to_string());
    }
    let match_bg = Rgba {
        a: 0.26,
        ..p.accent_primary
    };
    let mut row = div()
        .flex()
        .items_baseline()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(px(13.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text_primary);
    let mut cursor = 0usize;
    for r in ranges {
        if r.start > cursor && r.start <= title.len() {
            row = row.child(title[cursor..r.start].to_string());
        }
        if r.end > r.start && r.end <= title.len() {
            row = row.child(
                div()
                    .px(px(1.5))
                    .rounded(px(3.0))
                    .bg(match_bg)
                    .text_color(p.text_primary)
                    .child(title[r.start..r.end].to_string()),
            );
        }
        cursor = cursor.max(r.end);
    }
    if cursor < title.len() {
        row = row.child(title[cursor..].to_string());
    }
    row
}

pub(crate) fn normalize_project_path_for_compare(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed == "/" {
        "/".to_string()
    } else {
        trimmed.trim_end_matches('/').to_lowercase()
    }
}

fn merge_stopped_subagents_into_state(
    state: &mut WorkspaceState,
    stopped_subagents: Option<HashMap<String, i64>>,
) {
    if let Some(stopped) = stopped_subagents {
        for (sub_id, stopped_at_ms) in stopped {
            state
                .stopped_subagents
                .entry(sub_id)
                .and_modify(|prev| *prev = (*prev).max(stopped_at_ms))
                .or_insert(stopped_at_ms);
        }
    }
}

fn apply_optimistic_subagent_stop_to_state(
    state: &mut WorkspaceState,
    subagent_id: &str,
    now_ms: i64,
) -> Vec<String> {
    let sub_id = subagent_id.trim();
    if !sub_id.is_empty() {
        state.stopped_subagents.insert(sub_id.to_string(), now_ms);
    }
    let matching_perm_ids: Vec<String> = state
        .pending_permissions
        .iter()
        .filter(|(_, perm)| perm.session_id == sub_id)
        .map(|(id, _)| id.clone())
        .collect();
    for perm_id in &matching_perm_ids {
        state.apply_hook_permission_resolved(perm_id);
    }
    state.apply_subagent_overlays_to_snapshot(now_ms);
    matching_perm_ids
}

fn reconcile_subagent_info_with_live_state(
    state: &WorkspaceState,
    mut sub_info: SubagentInfo,
    now_ms: i64,
) -> SubagentInfo {
    let is_stopped = state
        .stopped_subagents
        .get(&sub_info.id)
        .is_some_and(|stopped_at| now_ms.saturating_sub(*stopped_at) < SUBAGENT_STOP_GUARD_MS);
    if is_stopped {
        sub_info.status = SessionStatus::Idle;
        sub_info.has_pending_permission = false;
        sub_info.activity.clear();
        sub_info.summary = SUBAGENT_STOPPED_SUMMARY.to_string();
        return sub_info;
    }
    if let Some(perm) = state
        .pending_permissions
        .values()
        .filter(|perm| perm.session_id == sub_info.id)
        .max_by_key(|perm| perm.created_at_ms)
    {
        sub_info.status = SessionStatus::WaitingPermission;
        sub_info.has_pending_permission = true;
        sub_info.activity.clear();
        let summary = perm.summary.trim();
        if !summary.is_empty() {
            sub_info.summary = format!("Chờ duyệt: {summary}");
        }
        if perm.created_at_ms > sub_info.updated_at_ms {
            sub_info.updated_at_ms = perm.created_at_ms;
        }
    }
    sub_info
}

fn begin_stop_subagent_attempt(
    state: &mut WorkspaceState,
    subagent_info_cache: &mut HashMap<String, SubagentInfo>,
    subagent_error_is_stop_warning: &mut bool,
    subagent_error_from_stop: &mut bool,
    subagent_id: &str,
    now_ms: i64,
) -> (Option<SubagentInfo>, Vec<String>) {
    state.subagent_error = None;
    *subagent_error_is_stop_warning = false;
    *subagent_error_from_stop = false;

    let pre_stop_subagent = state
        .snapshot
        .sessions
        .iter()
        .flat_map(|sess| sess.subagents.iter())
        .find(|sub| sub.id == subagent_id)
        .cloned()
        .or_else(|| subagent_info_cache.get(subagent_id).cloned());

    state.subagent_stopping_ids.insert(subagent_id.to_string());
    let removed_perms = apply_optimistic_subagent_stop_to_state(state, subagent_id, now_ms);
    if let Some(cached) = subagent_info_cache.get_mut(subagent_id) {
        cached.status = SessionStatus::Idle;
        cached.has_pending_permission = false;
        cached.activity.clear();
        cached.summary = SUBAGENT_STOPPED_SUMMARY.to_string();
    }
    (pre_stop_subagent, removed_perms)
}

#[allow(clippy::too_many_arguments)]
fn apply_stop_subagent_result(
    state: &mut WorkspaceState,
    subagent_info_cache: &mut HashMap<String, SubagentInfo>,
    subagent_error_is_stop_warning: &mut bool,
    subagent_error_from_stop: &mut bool,
    subagent_id: &str,
    pre_stop_subagent: Option<SubagentInfo>,
    result: Result<StopSubagentOutcome, String>,
    done_now: i64,
) {
    state.subagent_stopping_ids.remove(subagent_id);
    match result {
        Ok(outcome) => {
            state
                .stopped_subagents
                .insert(subagent_id.to_string(), done_now);
            if let Some(warning) = outcome
                .warning
                .as_deref()
                .map(str::trim)
                .filter(|w| !w.is_empty())
            {
                state.subagent_error = Some(format!("Đã dừng subagent (cảnh báo LS: {warning})"));
                *subagent_error_is_stop_warning = true;
                *subagent_error_from_stop = true;
            }
        }
        Err(err) => {
            state.stopped_subagents.remove(subagent_id);
            if let Some(prev) = pre_stop_subagent {
                for sess in &mut state.snapshot.sessions {
                    if let Some(sub) = sess.subagents.iter_mut().find(|s| s.id == subagent_id) {
                        *sub = prev.clone();
                    }
                }
                if subagent_info_cache.contains_key(subagent_id) {
                    subagent_info_cache.insert(subagent_id.to_string(), prev);
                }
            } else {
                subagent_info_cache.remove(subagent_id);
            }
            state.subagent_error = Some(err);
            *subagent_error_is_stop_warning = false;
            *subagent_error_from_stop = true;
        }
    }
    state.apply_subagent_overlays_to_snapshot(done_now);
}

fn load_snapshot_and_overrides(
    paths: &WorkspacePaths,
    store: Option<&SettingsStore>,
    now_ms: i64,
) -> Result<(WorkspaceSnapshotWithMeta, Option<StateOverrides>), agent_desk_core::models::CoreError>
{
    let meta = load_workspace_snapshot_with_meta(paths, store, now_ms)?;
    let overrides = match store {
        Some(store) => {
            let (ov, _warnings) = read_state_overrides(store)?;
            Some(ov)
        }
        None => None,
    };
    Ok((meta, overrides))
}

#[cfg(test)]
fn reload_workspace_state_with_stopped(
    paths: &WorkspacePaths,
    store: Option<&SettingsStore>,
    state: &mut WorkspaceState,
    stopped_subagents: Option<HashMap<String, i64>>,
    now_ms: i64,
) {
    merge_stopped_subagents_into_state(state, stopped_subagents);
    match load_snapshot_and_overrides(paths, store, now_ms) {
        Ok((meta, overrides)) => {
            state.replace_snapshot_with_meta(meta, overrides.as_ref(), now_ms);
            ensure_active_session_messages_in(paths, store, state);
        }
        Err(err) => {
            state.load_error = Some(format!("Không thể tải workspace: {err}"));
        }
    }
}

#[cfg(test)]
fn reload_workspace_state_with_store(
    paths: &WorkspacePaths,
    store: Option<&SettingsStore>,
    state: &mut WorkspaceState,
    now_ms: i64,
) {
    reload_workspace_state_with_stopped(paths, store, state, None, now_ms);
}

#[cfg(test)]
fn reload_workspace_state(paths: &WorkspacePaths, state: &mut WorkspaceState, now_ms: i64) {
    reload_workspace_state_with_store(paths, None, state, now_ms);
}

pub(crate) fn empty_state_card(message: &'static str) -> Div {
    div()
        .p(px(16.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(rgb(0x27272a))
        .bg(rgb(0x111113))
        .text_sm()
        .text_color(rgb(0xa1a1aa))
        .child(message)
}

/// State for the floating session-item lifecycle status picker popover.
#[derive(Debug, Clone)]
pub(crate) struct SessionLifecyclePopoverState {
    pub(crate) session_id: String,
    pub(crate) anchor: Point<Pixels>,
}

/// Pure-GPUI 3-column desktop workspace view (`Sidebar | Session Inbox | Chat Stream`).
pub struct AgentDeskView {
    pub(crate) paths: WorkspacePaths,
    pub(crate) state: WorkspaceState,
    acp: Arc<AgentRuntime>,
    pub(crate) server_handle: Option<Arc<EmbeddedServerHandle>>,
    pub(crate) server_status: ServerRuntimeStatus,
    keep_awake: Arc<KeepAwakeManager>,
    pub(crate) settings_store: Option<Arc<SettingsStore>>,
    auto_approve: Arc<AutoApproveManager>,
    pub(crate) access_urls: Vec<AccessEndpoint>,
    pub(crate) tunnel_state: TunnelState,
    pub(crate) keep_awake_enabled: bool,
    pub(crate) keep_awake_pending: bool,
    pub(crate) auto_approve_pending: bool,
    pub(crate) copied_url: Option<String>,
    pub(crate) composer: Entity<ComposerView>,
    pub(crate) wizard_input: Entity<ComposerView>,
    pub(crate) spotlight_input: Entity<ComposerView>,
    pub(crate) rename_input: Entity<ComposerView>,
    pub(crate) label_name_input: Entity<ComposerView>,
    pub(crate) group_name_input: Entity<ComposerView>,
    pub(crate) quote_edit_input: Entity<ComposerView>,
    pub(crate) wf_checkpoint_note_input: Entity<ComposerView>,
    pub(crate) feat_title_input: Entity<ComposerView>,
    pub(crate) feat_req_input: Entity<ComposerView>,
    pub(crate) feat_task_title_input: Entity<ComposerView>,
    pub(crate) feat_task_desc_input: Entity<ComposerView>,
    pub(crate) feat_checkpoint_note_input: Entity<ComposerView>,
    pub(crate) wf_tpl_name_input: Entity<ComposerView>,
    pub(crate) wf_tpl_desc_input: Entity<ComposerView>,
    pub(crate) wf_run_name_input: Entity<ComposerView>,
    pub(crate) wf_run_session_title_input: Entity<ComposerView>,
    pub(crate) wf_run_input_title_input: Entity<ComposerView>,
    pub(crate) wf_run_input_desc_input: Entity<ComposerView>,
    pub(crate) wf_step_title_input: Entity<ComposerView>,
    pub(crate) wf_step_prompt_input: Entity<ComposerView>,
    pub(crate) wf_run_editor_workspace_input: Entity<ComposerView>,
    pub(crate) wf_attach_search_input: Entity<ComposerView>,
    pub(crate) aut_name_input: Entity<ComposerView>,
    pub(crate) aut_once_datetime_input: Entity<ComposerView>,
    pub(crate) aut_time_of_day_input: Entity<ComposerView>,
    pub(crate) aut_days_of_month_input: Entity<ComposerView>,
    pub(crate) aut_interval_minutes_input: Entity<ComposerView>,
    pub(crate) aut_skip_date_from_input: Entity<ComposerView>,
    pub(crate) aut_skip_date_to_input: Entity<ComposerView>,
    pub(crate) aut_prompt_input: Entity<ComposerView>,
    pub(crate) aut_input_title_input: Entity<ComposerView>,
    pub(crate) aut_input_desc_input: Entity<ComposerView>,
    pub(crate) script_name_input: Entity<ComposerView>,
    pub(crate) script_command_input: Entity<ComposerView>,
    pub(crate) script_timeout_input: Entity<ComposerView>,
    pub(crate) ra_pin_input: Entity<ComposerView>,
    pub(crate) ra_name_input: Entity<ComposerView>,
    pub(crate) ra_port_input: Entity<ComposerView>,
    pub(crate) ra_roots_input: Entity<ComposerView>,
    pub(crate) update_repo_input: Entity<ComposerView>,
    pub(crate) update_repo_draft: String,
    pub(crate) update_repo_error: Option<String>,
    pub(crate) update_state: crate::update_state::AppUpdateState,
    pub(crate) update_transport: Arc<dyn agent_desk_core::updater::UpdateHttpTransport>,
    pub(crate) update_event_tx: mpsc::Sender<crate::update_state::UpdateBackgroundEvent>,
    pub(crate) pm_create_name_input: Entity<ComposerView>,
    pub(crate) pm_create_parent_input: Entity<ComposerView>,
    pub(crate) pm_clone_url_input: Entity<ComposerView>,
    pub(crate) pm_clone_parent_input: Entity<ComposerView>,
    pub(crate) pm_clone_folder_input: Entity<ComposerView>,
    pub(crate) pm_clone_token_input: Entity<ComposerView>,
    pub(crate) pm_default_ws_input: Entity<ComposerView>,
    pub(crate) gf_comment_input: Entity<ComposerView>,
    pub(crate) gf_merge_message_input: Entity<ComposerView>,
    pub(crate) gf_branch_search_input: Entity<ComposerView>,
    pub(crate) gf_account_label_input: Entity<ComposerView>,
    pub(crate) gf_account_base_url_input: Entity<ComposerView>,
    pub(crate) gf_account_token_input: Entity<ComposerView>,
    pub(crate) gf_remote_query_input: Entity<ComposerView>,
    pub(crate) gf_create_repo_name_input: Entity<ComposerView>,
    pub(crate) gf_create_repo_desc_input: Entity<ComposerView>,
    pub(crate) ext_search_input: Entity<ComposerView>,
    pub(crate) ext_name_input: Entity<ComposerView>,
    pub(crate) ext_title_input: Entity<ComposerView>,
    pub(crate) ext_desc_input: Entity<ComposerView>,
    pub(crate) ext_body_input: Entity<ComposerView>,
    pub(crate) ext_skills_input: Entity<ComposerView>,
    pub(crate) ext_kv_key_input: Entity<ComposerView>,
    pub(crate) ext_kv_val_input: Entity<ComposerView>,
    pub(crate) model_search_input: Entity<ComposerView>,
    pub(crate) active_wizard_perm_id: Option<String>,
    pub(crate) synced_wizard_target: Option<(String, usize)>,
    pub(crate) synced_wf_checkpoint_key: Option<(String, isize)>,
    expanded_perm_args: HashSet<String>,
    deciding_ls_perm_ids: HashSet<String>,
    _wizard_observe_subscription: Subscription,
    _spotlight_observe_subscription: Subscription,
    _markdown_editor_observe_subscription: Subscription,
    _wf_observe_subscriptions: Vec<Subscription>,
    _acp_pump_task: Task<()>,
    _server_ui_pump_task: Option<Task<()>>,
    _voice_event_pump_task: Task<()>,
    _notif_event_pump_task: Task<()>,
    _window_activation_sub: Subscription,
    _update_event_pump_task: Task<()>,
    _update_auto_check_task: Option<Task<()>>,
    pub(crate) voice_runtime: Arc<DesktopVoiceRuntime>,
    desktop_notifications: Arc<DesktopNotificationService>,
    main_window_handle: AnyWindowHandle,
    pub(crate) voice_req_seq: u64,
    pub(crate) voice_stt_starting: bool,
    pub(crate) voice_stt_cancel_pending: bool,
    pub(crate) voice_stt_ended_gen: u64,
    pub(crate) voice_stt_last_final_gen: u64,
    pub(crate) last_voice_target: Option<VoiceTarget>,
    pub(crate) voice_settings_modal_scroll: ScrollHandle,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) focused_column: Option<crate::shell_layout::FocusedColumn>,
    pub(crate) sidebar_nav_item: Option<crate::sidebar_view::SidebarNavItem>,
    modal_previous_focus: Option<FocusHandle>,
    pub(crate) sidebar_scroll: ScrollHandle,
    spotlight_scroll: ScrollHandle,
    spotlight_detail_scroll: ScrollHandle,
    label_manager_scroll: ScrollHandle,
    group_manager_scroll: ScrollHandle,
    group_members_scroll: ScrollHandle,
    pub(crate) attach_parent_scroll: ScrollHandle,
    pub(crate) move_project_scroll: ScrollHandle,
    pub(crate) gf_cherry_pick_scroll: ScrollHandle,
    pub(crate) labels_popover_scroll: ScrollHandle,
    pub(crate) group_popover_scroll: ScrollHandle,
    pub(crate) wf_runs_scroll: ScrollHandle,
    pub(crate) wf_run_detail_scroll: ScrollHandle,
    pub(crate) wf_templates_scroll: ScrollHandle,
    pub(crate) wf_modal_scroll: ScrollHandle,
    pub(crate) feat_list_scroll: ScrollHandle,
    pub(crate) feat_detail_scroll: ScrollHandle,
    pub(crate) aut_schedules_scroll: ScrollHandle,
    pub(crate) remote_access_scroll: ScrollHandle,
    pub(crate) agent_model_list_scroll: ScrollHandle,
    pub(crate) project_manager_scroll: ScrollHandle,
    pub(crate) shortcuts_modal_scroll: ScrollHandle,
    pub(crate) secondary_pane_scrolls: HashMap<String, ScrollHandle>,
    pub(crate) active_split_drag: Option<ActiveSplitDrag>,
    /// In-progress column resize drag (sidebar/inbox gutters, spec §4.5).
    pub(crate) column_drag: Option<ColumnResizeDrag>,
    /// In-progress horizontal split drag between Chat and the right Git Diff pane.
    pub(crate) diff_split_drag: Option<DiffSplitDrag>,
    /// Active tab in the chat right split pane (`Diff` or `Files`).
    pub(crate) right_pane_tab: crate::shell_layout::RightPaneTab,
    /// Whether the Files tab content is currently shown in the right split pane.
    /// Kept separate from `markdown_panel.is_open()` so switching to `Diff` preserves unsaved edits.
    pub(crate) right_pane_files_visible: bool,
    /// Desktop `MarkdownPanel` state shared with the right split pane.
    pub(crate) markdown_panel: crate::markdown_panel_state::MarkdownPanelState,
    /// Editable Markdown buffer hosted inside `MarkdownPanel` Edit mode.
    pub(crate) markdown_panel_editor: Entity<ComposerView>,
    /// Inline review comment text input inside `MarkdownPanel` / `CodeReadView`.
    pub(crate) markdown_comment_input: Entity<ComposerView>,
    /// Overall review note text input inside the Review Tray.
    pub(crate) markdown_review_note_input: Entity<ComposerView>,
    /// Scroll handle for `MarkdownPanel` Read mode.
    pub(crate) markdown_panel_scroll: ScrollHandle,
    /// Open project `…` context menu popover (spec §4.6), rendered at root.
    pub(crate) sidebar_popover: Option<SidebarPopoverState>,
    /// Cached `git remote get-url origin` results keyed by workspace path.
    pub(crate) sidebar_project_remote_cache: HashMap<String, Option<String>>,
    /// Whether the Inbox header view/project/group switcher popover is open.
    pub(crate) inbox_view_switcher_open: bool,
    /// Anchor position for the Inbox header switcher popover.
    pub(crate) inbox_view_switcher_anchor: Point<Pixels>,
    /// Scroll handle for the Inbox header switcher popover body.
    pub(crate) inbox_view_switcher_scroll: ScrollHandle,
    /// Whether the Inbox filter popover is currently open (rendered at root).
    pub(crate) inbox_filter_open: bool,
    /// Anchor position for the Inbox filter popover.
    #[allow(dead_code)]
    pub(crate) inbox_filter_anchor: Point<Pixels>,
    /// Scroll handle for the Inbox filter popover body.
    #[allow(dead_code)]
    pub(crate) inbox_filter_scroll: ScrollHandle,
    /// Open right-click / `⋯` Session Context Menu popover (rendered at root).
    pub(crate) session_context_menu: Option<SessionContextMenuState>,
    /// Open session-item lifecycle status picker popover (rendered at root).
    pub(crate) session_lifecycle_popover: Option<SessionLifecyclePopoverState>,
    /// Whether the compact Composer `+` menu popover is currently open.
    pub(crate) composer_plus_menu_open: bool,
    /// Whether the inline Sub-session (`ChatThreadBar`) popover above the composer is open.
    pub(crate) composer_thread_menu_open: bool,
    /// Whether the project selector popover on a plain new-session draft pill is open.
    pub(crate) composer_draft_project_menu_open: bool,
    /// Window-space anchor position for the open chat header dropdown (`Lifecycle`, `Labels`, `Group`, `SessionMenu`).
    pub(crate) header_popover_anchor: Option<Point<Pixels>>,
    /// Active keyboard highlight index for the currently open non-search dropdown/menu.
    pub(crate) menu_nav_index: Option<usize>,
    /// Active keyboard highlight index for selection modals (`MoveProject`, `AttachParent`).
    pub(crate) modal_nav_index: Option<usize>,
    /// Active keyboard highlight index inside the unified Agent/Model picker.
    pub(crate) model_picker_nav_index: Option<usize>,
    /// Scroll handle for the unified Agent/Model picker list.
    pub(crate) model_picker_scroll: ScrollHandle,
    /// Scroll handle for the Composer Skill picker list.
    pub(crate) skill_picker_scroll: ScrollHandle,
    /// Scroll handle for the Composer Draft Project picker list.
    pub(crate) draft_project_scroll: ScrollHandle,
    /// Currently hovered tick index on the right-edge user-message bookmark rail.
    pub(crate) toc_hovered_index: Option<usize>,
    /// Active `"Copied"` chip key (cleared automatically after 1.8s).
    pub(crate) copied_feedback_key: Option<String>,
    copied_feedback_seq: u64,
    /// Generation-guarded slide transition state for the Sidebar column.
    pub(crate) sidebar_transition: crate::motion::SidebarTransition,
    /// Last observed viewport width (px), used to compute Sidebar slide targets on toggle.
    last_window_w: f32,
    /// Active or completed drag-to-select text state inside chat message bubbles.
    pub(crate) chat_selection: Option<crate::text_select::ChatTextSelection>,
    /// Prepainted `TextLayout` registry backing drag-to-select hit-testing.
    pub(crate) text_layouts: crate::text_select::TextLayoutRegistry,
    last_text_layout_session_id: Option<String>,
    pub(crate) inbox_list: ListState,
    pub(crate) chat_list: ListState,
    pub(crate) draft_optimistic_list: ListState,
    pub(crate) chat_load_more_in_flight: bool,
    chat_load_more_gen: u64,
    pub(crate) diff_list: ListState,
    pub(crate) inbox_rows: Vec<InboxRow>,
    pub(crate) chat_rows: Vec<ChatRow>,
    pub(crate) diff_rows: Vec<DiffRow>,
    pub(crate) labels_by_id: HashMap<String, SessionLabel>,
    pub(crate) groups_by_id: HashMap<String, SessionGroup>,
    skills_generation: u64,
    subagent_load_generation: u64,
    subagent_load_in_flight: bool,
    pub(crate) subagent_info_cache: HashMap<String, SubagentInfo>,
    subagent_error_is_stop_warning: bool,
    subagent_error_from_stop: bool,
    pub(crate) expanded_idle_subagents_sessions: HashSet<String>,
    pub(crate) expanded_finished_subagents_sessions: HashSet<String>,
    reload_in_flight: bool,
    reload_queued: bool,
    reload_clear_errors_pending: bool,
    _subagent_poll_task: Option<Task<()>>,
    last_stream_flush_at: Option<Instant>,
    stream_flush_dirty: bool,
    _stream_flush_task: Option<Task<()>>,
    wf_prompt_guard_in_flight: HashSet<String>,
    wf_queue_guard_in_flight: HashSet<String>,
    pub(crate) wf_attach_submit_in_flight: bool,
    pub(crate) workflow_refresh_generation: u64,
    pub(crate) automation_refresh_generation: u64,
    pub(crate) feature_refresh_generation: u64,
    /// TTL cache shared with the embedded server for `@` mention file listing.
    pub(crate) workspace_file_cache: Arc<WorkspaceFileCache>,
    /// When `Some(session_id)`, this window is a full-functional standalone session window
    /// (chat + composer + header + bottom bar + overlays) without sidebar/inbox chrome.
    pub(crate) detached_session_id: Option<String>,
    /// Forwarders delivering live `AcpEvent` batches from the main window to open detached windows.
    /// Closed windows drop their receiver and are pruned automatically on send.
    detached_acp_txs: Vec<mpsc::Sender<AcpEvent>>,
}

impl AgentDeskView {
    /// Initializes the 3-column view, focuses the root handle, loads initial workspace data,
    /// wires the interactive Composer, and starts the zero-polling ACP & server UI event pumps.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        paths: WorkspacePaths,
        acp: Arc<AgentRuntime>,
        acp_rx: mpsc::Receiver<AcpEvent>,
        server_handle: Option<Arc<EmbeddedServerHandle>>,
        server_status: ServerRuntimeStatus,
        keep_awake: Arc<KeepAwakeManager>,
        settings_store: Option<Arc<SettingsStore>>,
        auto_approve: Arc<AutoApproveManager>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_inner(
            paths,
            acp,
            acp_rx,
            server_handle,
            server_status,
            keep_awake,
            settings_store,
            auto_approve,
            None,
            window,
            cx,
        )
    }

    /// Initializes a full-functional detached session window bound to `session_id`
    /// while sharing the same runtime, server handle, store, and live event streams.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_detached(
        paths: WorkspacePaths,
        acp: Arc<AgentRuntime>,
        acp_rx: mpsc::Receiver<AcpEvent>,
        server_handle: Option<Arc<EmbeddedServerHandle>>,
        server_status: ServerRuntimeStatus,
        keep_awake: Arc<KeepAwakeManager>,
        settings_store: Option<Arc<SettingsStore>>,
        auto_approve: Arc<AutoApproveManager>,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_inner(
            paths,
            acp,
            acp_rx,
            server_handle,
            server_status,
            keep_awake,
            settings_store,
            auto_approve,
            Some(session_id),
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_inner(
        paths: WorkspacePaths,
        acp: Arc<AgentRuntime>,
        acp_rx: mpsc::Receiver<AcpEvent>,
        server_handle: Option<Arc<EmbeddedServerHandle>>,
        server_status: ServerRuntimeStatus,
        keep_awake: Arc<KeepAwakeManager>,
        settings_store: Option<Arc<SettingsStore>>,
        auto_approve: Arc<AutoApproveManager>,
        detached_session_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);

        let init_now_ms = now_epoch_ms();
        if let Some(store) = settings_store.as_deref() {
            let _ = ensure_default_labels_seeded(store, &paths, init_now_ms);
        }

        let mut state =
            match load_snapshot_and_overrides(&paths, settings_store.as_deref(), init_now_ms) {
                Ok((meta, overrides)) => {
                    let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
                    if let Some(handle) = &server_handle {
                        merge_stopped_subagents_into_state(
                            &mut state,
                            Some(handle.active_stopped_subagents()),
                        );
                    }
                    state.replace_snapshot_with_meta(meta, overrides.as_ref(), init_now_ms);
                    state
                }
                Err(err) => WorkspaceState::from_error(format!("Không thể tải workspace: {err}")),
            };
        state.auto_approve = auto_approve.snapshot();
        if let Some(store) = settings_store.as_deref() {
            if let Ok(agent_settings) = store.get_coding_agent_settings() {
                state.apply_coding_agent_settings(agent_settings);
            }
            state.shortcut_overrides = load_shortcut_overrides(store);
            state.split_workspace = SplitWorkspaceManager::load_from_store(store);
        }
        state.apply_models_catalog_with_statuses(acp.models_catalog(), acp.discovery_statuses());
        state.refresh_available_install_tools_sync();
        state.sync_split_layout_with_selection(init_now_ms);
        apply_workflow_engine_availability(&mut state.workflows, server_handle.is_some());
        apply_automation_engine_availability(&mut state.automations, server_handle.is_some());

        let view_weak = cx.entity().downgrade();
        let composer = cx.new(|cx| {
            let submit_weak = view_weak.clone();
            let mut input = ComposerView::new(
                composer_placeholder(None, None, &ComposerEligibility::Enabled),
                move |prompt, window, cx| {
                    let _ = submit_weak.update(cx, |this, cx| {
                        this.submit_prompt(prompt, window, cx);
                    });
                },
                cx,
            );
            let paste_weak = view_weak.clone();
            input.set_on_paste_image(move |image, window, cx| {
                let _ = paste_weak.update(cx, |this, cx| {
                    this.handle_composer_paste_image(image, window, cx);
                });
            });
            let confirm_weak = view_weak.clone();
            input.set_on_popup_confirm(move |window, cx| {
                let _ = confirm_weak.update(cx, |this, cx| {
                    if this.state.prompt_mention_popup.is_open() {
                        this.handle_prompt_mention_confirm(window, cx);
                    }
                });
            });
            let navigate_weak = view_weak.clone();
            input.set_on_navigate(move |delta, _window, cx| {
                let _ = navigate_weak.update(cx, |this, cx| {
                    if this.state.prompt_mention_popup.is_open() {
                        this.handle_prompt_mention_navigate(delta, cx);
                    }
                });
            });
            let esc_weak = view_weak.clone();
            input.set_on_escape(move |window, cx| {
                let _ = esc_weak.update(cx, |this, cx| {
                    this.handle_composer_escape(window, cx);
                });
            });
            input.set_markdown_editing(true);
            input.set_highlight_mentions(true);
            input
        });

        let quote_edit_save_weak = cx.entity().downgrade();
        let quote_edit_esc_weak = cx.entity().downgrade();
        let quote_edit_input = cx.new(|cx| {
            let mut input = ComposerView::new(
                "Chỉnh sửa đoạn trích dẫn...",
                move |_prompt, window, cx| {
                    let _ = quote_edit_save_weak.update(cx, |this, cx| {
                        this.handle_save_quote_edit(window, cx);
                    });
                },
                cx,
            );
            input.set_allow_empty_submit(true);
            input.set_clear_on_submit(false);
            input.set_on_escape(move |window, cx| {
                let _ = quote_edit_esc_weak.update(cx, |this, cx| {
                    this.handle_cancel_quote_edit(window, cx);
                });
            });
            input
        });

        let wizard_weak = cx.entity().downgrade();
        let wizard_input = cx.new(|cx| {
            let mut input = ComposerView::new(
                "Nhập câu trả lời khác (tùy chọn)...",
                move |_prompt, window, cx| {
                    let _ = wizard_weak.update(cx, |this, cx| {
                        this.handle_wizard_enter(window, cx);
                    });
                },
                cx,
            );
            input.set_allow_empty_submit(true);
            input.set_clear_on_submit(false);
            input
        });
        let wizard_observe_subscription = cx.observe(&wizard_input, |this, input, cx| {
            this.handle_wizard_input_changed(&input, cx);
        });

        let spotlight_submit_weak = cx.entity().downgrade();
        let spotlight_esc_weak = cx.entity().downgrade();
        let spotlight_nav_weak = cx.entity().downgrade();
        let spotlight_tab_weak = cx.entity().downgrade();
        let spotlight_right_weak = cx.entity().downgrade();
        let spotlight_left_weak = cx.entity().downgrade();
        let spotlight_input = cx.new(|cx| {
            let mut input = ComposerView::new(
                "Search projects, groups, sessions...",
                move |_query, window, cx| {
                    let _ = spotlight_submit_weak.update(cx, |this, cx| {
                        this.handle_spotlight_submit(window, cx);
                    });
                },
                cx,
            );
            input.set_single_line(true);
            input.set_borderless(true);
            input.set_allow_empty_submit(true);
            input.set_clear_on_submit(false);
            input.set_on_escape(move |window, cx| {
                let _ = spotlight_esc_weak.update(cx, |this, cx| {
                    this.handle_spotlight_escape(window, cx);
                });
            });
            input.set_on_navigate(move |delta, _window, cx| {
                let _ = spotlight_nav_weak.update(cx, |this, cx| {
                    this.handle_spotlight_navigate(delta, cx);
                });
            });
            input.set_on_tab(move |shift, _window, cx| {
                let _ = spotlight_tab_weak.update(cx, |this, cx| {
                    this.handle_spotlight_tab(shift, cx);
                });
            });
            input.set_on_right_at_end(move |_window, cx| {
                let _ = spotlight_right_weak.update(cx, |this, cx| {
                    this.handle_spotlight_right_at_end(cx);
                });
            });
            input.set_on_left_capture(move |_window, cx| {
                let _ = spotlight_left_weak.update(cx, |this, cx| {
                    this.handle_spotlight_left_from_actions(cx);
                });
            });
            input
        });
        let spotlight_observe_subscription = cx.observe(&spotlight_input, |this, input, cx| {
            this.handle_spotlight_input_changed(&input, cx);
        });

        let md_esc_weak = cx.entity().downgrade();
        let markdown_panel_editor = cx.new(|cx| {
            let mut input = ComposerView::new("Write Markdown...", |_text, _window, _cx| {}, cx);
            input.set_markdown_editing(true);
            input.set_allow_empty_submit(true);
            input.set_clear_on_submit(false);
            input.set_borderless(true);
            input.set_on_escape(move |window, cx| {
                let _ = md_esc_weak.update(cx, |this, cx| {
                    this.handle_close_markdown_panel(cx);
                    window.focus(&this.focus_handle);
                });
            });
            input
        });
        let markdown_editor_observe_subscription =
            cx.observe(&markdown_panel_editor, |this, input, cx| {
                if this.markdown_panel.is_open()
                    && this.markdown_panel.mode
                        == crate::markdown_panel_state::MarkdownPanelMode::Edit
                {
                    let content = input.read(cx).content().to_string();
                    let was_dirty = this.markdown_panel.dirty;
                    this.markdown_panel.mark_dirty(&content);
                    if this.markdown_panel.dirty != was_dirty {
                        cx.notify();
                    }
                }
            });

        let md_comment_submit_weak = cx.entity().downgrade();
        let markdown_comment_input = cx.new(|cx| {
            let mut input = ComposerView::new(
                "Write a review comment...",
                move |_text, _window, cx| {
                    let _ = md_comment_submit_weak.update(cx, |this, cx| {
                        this.handle_submit_inline_comment(cx);
                    });
                },
                cx,
            );
            input.set_clear_on_submit(false);
            input.set_borderless(true);
            input
        });

        let md_review_note_submit_weak = cx.entity().downgrade();
        let markdown_review_note_input = cx.new(|cx| {
            let mut input = ComposerView::new(
                "Overall review note (optional)...",
                move |_text, _window, cx| {
                    let _ = md_review_note_submit_weak.update(cx, |this, cx| {
                        this.handle_submit_review_tray(cx);
                    });
                },
                cx,
            );
            input.set_allow_empty_submit(true);
            input.set_clear_on_submit(false);
            input.set_borderless(true);
            input
        });

        let rename_submit_weak = cx.entity().downgrade();
        let rename_esc_weak = cx.entity().downgrade();
        let rename_input = cx.new(|cx| {
            let mut input = ComposerView::new(
                "Nhập tiêu đề mới (để trống để khôi phục tên gốc)...",
                move |title, window, cx| {
                    let _ = rename_submit_weak.update(cx, |this, cx| {
                        this.submit_inline_rename(title, window, cx);
                    });
                },
                cx,
            );
            input.set_single_line(true);
            input.set_borderless(true);
            input.set_allow_empty_submit(true);
            input.set_clear_on_submit(false);
            input.set_on_escape(move |window, cx| {
                let _ = rename_esc_weak.update(cx, |this, cx| {
                    this.cancel_inline_rename(window, cx);
                });
            });
            input
        });

        let label_submit_weak = cx.entity().downgrade();
        let label_esc_weak = cx.entity().downgrade();
        let label_name_input = cx.new(|cx| {
            let mut input = ComposerView::new(
                "Tên nhãn (tối đa 32 ký tự)...",
                move |name, window, cx| {
                    let _ = label_submit_weak.update(cx, |this, cx| {
                        this.submit_label_form(name, window, cx);
                    });
                },
                cx,
            );
            input.set_single_line(true);
            input.set_borderless(true);
            input.set_allow_empty_submit(true);
            input.set_clear_on_submit(false);
            input.set_on_escape(move |window, cx| {
                let _ = label_esc_weak.update(cx, |this, cx| {
                    this.handle_label_input_escape(window, cx);
                });
            });
            input
        });

        let group_submit_weak = cx.entity().downgrade();
        let group_esc_weak = cx.entity().downgrade();
        let group_name_input = cx.new(|cx| {
            let mut input = ComposerView::new(
                format!("Tên nhóm (tối đa {MAX_GROUP_NAME_CHARS} ký tự)..."),
                move |name, window, cx| {
                    let _ = group_submit_weak.update(cx, |this, cx| {
                        this.submit_group_form(name, window, cx);
                    });
                },
                cx,
            );
            input.set_single_line(true);
            input.set_borderless(true);
            input.set_allow_empty_submit(true);
            input.set_clear_on_submit(false);
            input.set_on_escape(move |window, cx| {
                let _ = group_esc_weak.update(cx, |this, cx| {
                    this.handle_group_input_escape(window, cx);
                });
            });
            input
        });

        let make_wf_modal_input =
            |placeholder: &'static str, single_line: bool, cx: &mut Context<Self>| {
                let esc_weak = cx.entity().downgrade();
                let tab_weak = cx.entity().downgrade();
                cx.new(|cx| {
                    let mut input = ComposerView::new(placeholder, |_, _, _| {}, cx);
                    input.set_single_line(single_line);
                    input.set_allow_empty_submit(true);
                    input.set_clear_on_submit(false);
                    input.set_on_escape(move |window, cx| {
                        let _ = esc_weak.update(cx, |this, cx| {
                            this.handle_wf_escape_or_close_modal(window, cx);
                        });
                    });
                    input.set_on_tab(move |shift, window, cx| {
                        let _ = tab_weak.update(cx, |this, cx| {
                            this.handle_modal_tab_cycle(shift, window, cx);
                        });
                    });
                    input
                })
            };

        let wf_cp_esc_weak = cx.entity().downgrade();
        let wf_checkpoint_note_input = cx.new(|cx| {
            let mut input = ComposerView::new(
                "Enter approval note / additional instructions (Shift+Enter for newline)...",
                |_, _, _| {},
                cx,
            );
            input.set_single_line(false);
            input.set_allow_empty_submit(true);
            input.set_clear_on_submit(false);
            input.set_on_escape(move |window, cx| {
                let _ = wf_cp_esc_weak.update(cx, |this, cx| {
                    this.handle_wf_escape_or_close_modal(window, cx);
                });
            });
            input
        });
        let make_feat_input =
            |placeholder: &'static str, single_line: bool, cx: &mut Context<Self>| {
                cx.new(|cx| {
                    let mut input = ComposerView::new(placeholder, |_, _, _| {}, cx);
                    input.set_single_line(single_line);
                    input.set_allow_empty_submit(true);
                    input.set_clear_on_submit(false);
                    input
                })
            };
        let feat_title_input = make_feat_input("Feature title (optional)...", true, cx);
        let feat_req_input = make_feat_input(
            "Describe the requirement (Shift+Enter for newline)...",
            false,
            cx,
        );
        let feat_task_title_input = make_feat_input("Task title...", true, cx);
        let feat_task_desc_input =
            make_feat_input("Task description (Shift+Enter for newline)...", false, cx);
        let feat_checkpoint_note_input =
            make_feat_input("Optional review note or retry instruction...", false, cx);
        let wf_tpl_name_input = make_wf_modal_input("Tên template (bắt buộc)...", true, cx);
        let wf_tpl_desc_input = make_wf_modal_input("Mô tả ngắn cho template...", true, cx);
        let wf_run_name_input = make_wf_modal_input("Tên workflow run (tùy chọn)...", true, cx);
        let wf_run_session_title_input =
            make_wf_modal_input("Tiêu đề phiên mới tạo (tùy chọn)...", true, cx);
        let wf_run_input_title_input = make_wf_modal_input("{{title}} (tùy chọn)...", true, cx);
        let wf_run_input_desc_input = make_wf_modal_input(
            "{{description}} (tùy chọn — Shift+Enter xuống dòng)...",
            false,
            cx,
        );
        let wf_step_title_input = make_wf_modal_input("Tiêu đề bước (tùy chọn)...", true, cx);
        let wf_step_prompt_input = make_wf_modal_input(
            "Nhập prompt cho Agent... (Shift+Enter xuống dòng)",
            false,
            cx,
        );
        {
            // Stage 2E-2: the shared step prompt input also hosts clipboard
            // image paste and the `@` workspace mention popup (routed to the
            // active step editor target inside workflow_view.rs).
            let paste_weak = cx.entity().downgrade();
            wf_step_prompt_input.update(cx, |input, _cx| {
                input.set_on_paste_image(move |image, window, cx| {
                    let _ = paste_weak.update(cx, |this, cx| {
                        this.handle_wf_step_paste_image(image, window, cx);
                    });
                });
            });
            let confirm_weak = cx.entity().downgrade();
            wf_step_prompt_input.update(cx, |input, _cx| {
                input.set_on_popup_confirm(move |window, cx| {
                    let _ = confirm_weak.update(cx, |this, cx| {
                        this.handle_wf_step_mention_confirm(window, cx);
                    });
                });
            });
            let navigate_weak = cx.entity().downgrade();
            wf_step_prompt_input.update(cx, |input, _cx| {
                input.set_on_navigate(move |delta, _window, cx| {
                    let _ = navigate_weak.update(cx, |this, cx| {
                        this.handle_wf_step_mention_navigate(delta, cx);
                    });
                });
            });
        }
        let wf_run_editor_workspace_input = {
            let esc_weak = cx.entity().downgrade();
            cx.new(|cx| {
                let mut input =
                    ComposerView::new("Đường dẫn thư mục dự án (workspace)...", |_, _, _| {}, cx);
                input.set_single_line(true);
                input.set_allow_empty_submit(true);
                input.set_clear_on_submit(false);
                input.set_on_escape(move |window, cx| {
                    let _ = esc_weak.update(cx, |this, cx| {
                        this.handle_wf_run_editor_cancel(window, cx);
                    });
                });
                input
            })
        };

        let aut_name_input = make_wf_modal_input("Tên lịch (bắt buộc)...", true, cx);
        let aut_once_datetime_input =
            make_wf_modal_input("YYYY-MM-DD HH:MM (giờ địa phương)...", true, cx);
        let aut_time_of_day_input = make_wf_modal_input("HH:MM (VD: 08:30)...", true, cx);
        let aut_days_of_month_input = make_wf_modal_input(
            "Ngày trong tháng, phân tách bởi dấu phẩy (VD: 1, 15)...",
            true,
            cx,
        );
        let aut_interval_minutes_input =
            make_wf_modal_input("Số phút giữa các lần chạy (VD: 30)...", true, cx);
        let aut_skip_date_from_input = make_wf_modal_input("YYYY-MM-DD...", true, cx);
        let aut_skip_date_to_input = make_wf_modal_input("Đến ngày (tùy chọn)...", true, cx);
        let aut_prompt_input = make_wf_modal_input(
            "Nhập prompt gửi cho agent... (Shift+Enter xuống dòng)",
            false,
            cx,
        );
        let aut_input_title_input = make_wf_modal_input("{{title}} (tùy chọn)...", true, cx);
        let aut_input_desc_input = make_wf_modal_input(
            "{{description}} (tùy chọn — Shift+Enter xuống dòng)...",
            false,
            cx,
        );
        let script_name_input = make_wf_modal_input("Tên script (VD: Check & Push)...", true, cx);
        let script_command_input =
            make_wf_modal_input("Lệnh shell (VD: git status && git push)...", false, cx);
        let script_timeout_input = make_wf_modal_input("Timeout (giây, VD: 60)...", true, cx);
        let ra_pin_input = make_wf_modal_input("Nhập mã PIN / token truy cập...", true, cx);
        let ra_name_input = make_wf_modal_input("VD: Mac mini Phòng làm việc...", true, cx);
        let ra_port_input = make_wf_modal_input("VD: 7420...", true, cx);
        let ra_roots_input = make_wf_modal_input(
            "Mỗi dòng hoặc phân cách dấu phẩy (để trống = không giới hạn)...",
            false,
            cx,
        );
        let initial_update_settings = settings_store
            .as_deref()
            .and_then(|store| store.get_update_settings().ok())
            .unwrap_or_default();
        let compile_time_update_repo = option_env!("AGENT_DESK_UPDATE_REPO").map(str::to_string);
        let install_capability = std::env::current_exe()
            .map(|exe| agent_desk_core::updater::detect_install_capability(&exe))
            .unwrap_or(
                agent_desk_core::updater::InstallCapability::ManualDownloadOnly {
                    reason: agent_desk_core::updater::ManualOnlyReason::NotRunningFromAppBundle,
                },
            );
        let update_state = crate::update_state::AppUpdateState::new(
            env!("CARGO_PKG_VERSION").to_string(),
            initial_update_settings.clone(),
            compile_time_update_repo,
            install_capability,
        );
        let update_transport: Arc<dyn agent_desk_core::updater::UpdateHttpTransport> =
            match agent_desk_server::ReqwestUpdateTransport::new(env!("CARGO_PKG_VERSION")) {
                Ok(transport) => Arc::new(transport),
                Err(err) => {
                    eprintln!("agent-desk: failed to initialize update HTTP transport: {err}");
                    Arc::new(agent_desk_core::updater::UnavailableUpdateTransport)
                }
            };
        let (update_event_tx, mut update_event_rx) =
            mpsc::channel::<crate::update_state::UpdateBackgroundEvent>();
        let initial_update_repo_draft = initial_update_settings.repo.clone();
        let update_repo_input = {
            let save_weak = cx.entity().downgrade();
            let initial_repo = initial_update_settings.repo;
            cx.new(|cx| {
                let mut input = ComposerView::new(
                    "owner/repo",
                    move |_text, _window, cx| {
                        let _ = save_weak.update(cx, |this, cx| {
                            this.save_update_repo_from_input(cx);
                        });
                    },
                    cx,
                );
                input.set_single_line(true);
                input.set_allow_empty_submit(true);
                input.set_clear_on_submit(false);
                if !initial_repo.is_empty() {
                    input.restore_text(initial_repo, cx);
                }
                input
            })
        };
        let pm_create_name_input = make_wf_modal_input("VD: my-awesome-app...", true, cx);
        let pm_create_parent_input =
            make_wf_modal_input("/Users/dev/Documents/my-project...", true, cx);
        let pm_clone_url_input =
            make_wf_modal_input("https://github.com/owner/repo.git hoặc git@...", true, cx);
        let pm_clone_parent_input =
            make_wf_modal_input("/Users/dev/Documents/my-project...", true, cx);
        let pm_clone_folder_input =
            make_wf_modal_input("Để trống để tự suy từ tên repository...", true, cx);
        let pm_clone_token_input =
            make_wf_modal_input("PAT dùng 1 lần (không lưu đĩa)...", true, cx);
        let pm_default_ws_input =
            make_wf_modal_input("/Users/dev/Documents/my-project...", true, cx);
        let gf_comment_input = make_wf_modal_input(
            "Write a comment or review feedback for this PR / MR...",
            false,
            cx,
        );
        let gf_merge_message_input = {
            let submit_weak = cx.entity().downgrade();
            let esc_weak = cx.entity().downgrade();
            let tab_weak = cx.entity().downgrade();
            cx.new(|cx| {
                let mut input = ComposerView::new(
                    "Commit message tùy chọn khi merge...",
                    move |_msg, window, cx| {
                        let _ = submit_weak.update(cx, |this, cx| {
                            this.confirm_gitforge_merge(window, cx);
                        });
                    },
                    cx,
                );
                input.set_single_line(true);
                input.set_allow_empty_submit(true);
                input.set_clear_on_submit(false);
                input.set_on_escape(move |window, cx| {
                    let _ = esc_weak.update(cx, |this, cx| {
                        this.handle_wf_escape_or_close_modal(window, cx);
                    });
                });
                input.set_on_tab(move |shift, window, cx| {
                    let _ = tab_weak.update(cx, |this, cx| {
                        this.handle_modal_tab_cycle(shift, window, cx);
                    });
                });
                input
            })
        };
        let gf_branch_search_input = {
            let submit_weak = cx.entity().downgrade();
            let esc_weak = cx.entity().downgrade();
            let nav_weak = cx.entity().downgrade();
            cx.new(|cx| {
                let mut input = ComposerView::new(
                    "Search target branch...",
                    move |_query, _window, cx| {
                        let _ = submit_weak.update(cx, |this, cx| {
                            this.confirm_gitforge_cherry_pick(cx);
                        });
                    },
                    cx,
                );
                input.set_single_line(true);
                input.set_allow_empty_submit(true);
                input.set_clear_on_submit(false);
                input.set_on_navigate(move |delta, _window, cx| {
                    let _ = nav_weak.update(cx, |this, cx| {
                        this.handle_gitforge_cherry_pick_navigate(delta, cx);
                    });
                });
                input.set_on_escape(move |window, cx| {
                    let _ = esc_weak.update(cx, |this, cx| {
                        this.handle_wf_escape_or_close_modal(window, cx);
                    });
                });
                input
            })
        };
        let gf_account_label_input = make_wf_modal_input(
            "Tên gợi nhớ (VD: GitHub cá nhân, GitLab Công ty)...",
            true,
            cx,
        );
        let gf_account_base_url_input = make_wf_modal_input(
            "Base URL (để trống cho github.com / gitlab.com hoặc domain tự host)...",
            true,
            cx,
        );
        let gf_account_token_input = make_wf_modal_input(
            "Personal Access Token (ghp_... hoặc glpat-...)...",
            true,
            cx,
        );
        let gf_remote_query_input = make_wf_modal_input("Lọc tên repo...", true, cx);
        let gf_create_repo_name_input =
            make_wf_modal_input("Tên repository mới (VD: my-service)...", true, cx);
        let gf_create_repo_desc_input = make_wf_modal_input("Mô tả ngắn (tuỳ chọn)...", true, cx);
        let ext_search_input = make_wf_modal_input("Search Extensions...", true, cx);
        let ext_name_input = make_wf_modal_input("Handle / Slug / Tên...", true, cx);
        let ext_title_input = make_wf_modal_input("Tên hiển thị / Command / URL...", true, cx);
        let ext_desc_input = make_wf_modal_input("Mô tả / Args / JSON...", false, cx);
        let ext_body_input = make_wf_modal_input("Instructions / SKILL.md body...", false, cx);
        let ext_skills_input = make_wf_modal_input("Skills CSV / Model ID...", true, cx);
        let ext_kv_key_input = make_wf_modal_input("KEY", true, cx);
        let ext_kv_val_input = make_wf_modal_input("VALUE", true, cx);
        let model_search_input = {
            let submit_weak = cx.entity().downgrade();
            let esc_weak = cx.entity().downgrade();
            let nav_weak = cx.entity().downgrade();
            let tab_weak = cx.entity().downgrade();
            cx.new(|cx| {
                let mut input = ComposerView::new(
                    "Search models...",
                    move |_query, window, cx| {
                        let _ = submit_weak.update(cx, |this, cx| {
                            this.handle_submit_model_search(window, cx);
                        });
                    },
                    cx,
                );
                input.set_single_line(true);
                input.set_borderless(true);
                input.set_allow_empty_submit(true);
                input.set_clear_on_submit(false);
                input.set_on_navigate(move |delta, _window, cx| {
                    let _ = nav_weak.update(cx, |this, cx| {
                        this.handle_model_picker_navigate(delta, cx);
                    });
                });
                input.set_on_tab(move |shift, window, cx| {
                    let _ = tab_weak.update(cx, |this, cx| {
                        this.handle_cycle_agent_picker_tab(shift, window, cx);
                    });
                });
                input.set_on_escape(move |window, cx| {
                    let _ = esc_weak.update(cx, |this, cx| {
                        this.handle_close_composer_pickers(cx);
                        let handle = this.composer.read(cx).focus_handle().clone();
                        window.focus(&handle);
                    });
                });
                input
            })
        };

        let wf_attach_search_input = {
            let submit_weak = cx.entity().downgrade();
            let esc_weak = cx.entity().downgrade();
            let nav_weak = cx.entity().downgrade();
            cx.new(|cx| {
                let mut input = ComposerView::new(
                    "Search workflow templates...",
                    move |_query, window, cx| {
                        let _ = submit_weak.update(cx, |this, cx| {
                            this.handle_submit_wf_attach_search(window, cx);
                        });
                    },
                    cx,
                );
                input.set_single_line(true);
                input.set_borderless(true);
                input.set_allow_empty_submit(true);
                input.set_clear_on_submit(false);
                input.set_on_navigate(move |delta, _window, cx| {
                    let _ = nav_weak.update(cx, |this, cx| {
                        this.handle_wf_attach_picker_navigate(delta, cx);
                    });
                });
                input.set_on_escape(move |window, cx| {
                    let _ = esc_weak.update(cx, |this, cx| {
                        this.handle_close_composer_pickers(cx);
                        let handle = this.composer.read(cx).focus_handle().clone();
                        window.focus(&handle);
                    });
                });
                input
            })
        };

        let wf_observe_subscriptions = vec![
            cx.observe(&wf_attach_search_input, |this, input, cx| {
                if !this.state.workflows.attach_popover_open {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.workflows.attach_popover_search_query != text {
                    this.state.workflows.attach_popover_search_query = text;
                    this.menu_nav_index = None;
                    cx.notify();
                }
            }),
            cx.observe(&model_search_input, |this, input, cx| {
                if !this.state.agent_picker_open && !this.state.model_picker_open {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.model_picker_search != text {
                    this.state.model_picker_search = text;
                    this.reset_model_picker_nav_index();
                    cx.notify();
                }
            }),
            cx.observe(&ext_search_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.observe_ext_input_change("search", text, cx);
            }),
            cx.observe(&ext_name_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.observe_ext_input_change("name", text, cx);
            }),
            cx.observe(&ext_title_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.observe_ext_input_change("title", text, cx);
            }),
            cx.observe(&ext_desc_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.observe_ext_input_change("desc", text, cx);
            }),
            cx.observe(&ext_body_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.observe_ext_input_change("body", text, cx);
            }),
            cx.observe(&ext_skills_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.observe_ext_input_change("skills", text, cx);
            }),
            cx.observe(&ext_kv_key_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.observe_ext_input_change("kv_key", text, cx);
            }),
            cx.observe(&ext_kv_val_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.observe_ext_input_change("kv_val", text, cx);
            }),
            cx.observe(&gf_comment_input, |this, input, cx| {
                if this.state.chat_view_mode != ChatViewMode::PullRequests {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.gitforge.comment_draft != text {
                    this.state.gitforge.comment_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&gf_merge_message_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::GitForgeMergeConfirm {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if let Some(d) = this.state.gitforge.merge_dialog.as_mut()
                    && d.commit_message_draft != text
                {
                    d.commit_message_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&gf_branch_search_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::GitForgeCherryPick {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if let Some(d) = this.state.gitforge.cherry_pick_dialog.as_mut()
                    && d.branch_search_draft != text
                {
                    d.branch_search_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&gf_account_label_input, |this, input, cx| {
                if !matches!(
                    this.state.active_modal,
                    ActiveModal::GitForgeAccounts | ActiveModal::Settings
                ) {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.gitforge.new_account_label_draft != text {
                    this.state.gitforge.new_account_label_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&gf_account_base_url_input, |this, input, cx| {
                if !matches!(
                    this.state.active_modal,
                    ActiveModal::GitForgeAccounts | ActiveModal::Settings
                ) {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.gitforge.new_account_base_url_draft != text {
                    this.state.gitforge.new_account_base_url_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&gf_account_token_input, |this, input, cx| {
                if !matches!(
                    this.state.active_modal,
                    ActiveModal::GitForgeAccounts | ActiveModal::Settings
                ) {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.gitforge.new_account_token_draft != text {
                    this.state.gitforge.new_account_token_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&gf_remote_query_input, |this, input, cx| {
                if !matches!(
                    this.state.active_modal,
                    ActiveModal::GitForgeAccounts | ActiveModal::Settings
                ) {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.gitforge.remote_repo_query_draft != text {
                    this.state.gitforge.remote_repo_query_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&gf_create_repo_name_input, |this, input, cx| {
                if !matches!(
                    this.state.active_modal,
                    ActiveModal::GitForgeAccounts | ActiveModal::Settings
                ) {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.gitforge.create_repo_name_draft != text {
                    this.state.gitforge.create_repo_name_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&gf_create_repo_desc_input, |this, input, cx| {
                if !matches!(
                    this.state.active_modal,
                    ActiveModal::GitForgeAccounts | ActiveModal::Settings
                ) {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.gitforge.create_repo_desc_draft != text {
                    this.state.gitforge.create_repo_desc_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&pm_create_name_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::ProjectManager {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.project_manager.create_name_draft != text {
                    this.state.project_manager.create_name_draft = text;
                    this.state.project_manager.error = None;
                    cx.notify();
                }
            }),
            cx.observe(&pm_create_parent_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::ProjectManager {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.project_manager.create_parent_draft != text {
                    this.state.project_manager.create_parent_draft = text;
                    this.state.project_manager.error = None;
                    cx.notify();
                }
            }),
            cx.observe(&pm_clone_url_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::ProjectManager {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.project_manager.clone_url_draft != text {
                    this.state.project_manager.clone_url_draft = text;
                    this.state.project_manager.error = None;
                    cx.notify();
                }
            }),
            cx.observe(&pm_clone_parent_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::ProjectManager {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.project_manager.clone_parent_draft != text {
                    this.state.project_manager.clone_parent_draft = text;
                    this.state.project_manager.error = None;
                    cx.notify();
                }
            }),
            cx.observe(&pm_clone_folder_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::ProjectManager {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.project_manager.clone_folder_draft != text {
                    this.state.project_manager.clone_folder_custom = !text.trim().is_empty();
                    this.state.project_manager.clone_folder_draft = text;
                    this.state.project_manager.error = None;
                    cx.notify();
                }
            }),
            cx.observe(&pm_clone_token_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::ProjectManager {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.project_manager.clone_token_draft != text {
                    this.state.project_manager.clone_token_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&pm_default_ws_input, |this, input, cx| {
                if !matches!(
                    this.state.active_modal,
                    ActiveModal::ProjectManager | ActiveModal::Settings
                ) {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.project_manager.default_workspace_dir_draft != text {
                    this.state.project_manager.default_workspace_dir_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&ra_pin_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::Settings {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.remote_access.pin_draft != text {
                    this.state.remote_access.pin_draft = text;
                    this.state.remote_access.error = None;
                    this.state.remote_access.notice = None;
                    cx.notify();
                }
            }),
            cx.observe(&ra_name_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::Settings {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.remote_access.name_draft != text {
                    this.state.remote_access.name_draft = text;
                    this.state.remote_access.error = None;
                    this.state.remote_access.notice = None;
                    cx.notify();
                }
            }),
            cx.observe(&ra_port_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::Settings {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.remote_access.port_draft != text {
                    this.state.remote_access.port_draft = text;
                    this.state.remote_access.error = None;
                    this.state.remote_access.notice = None;
                    cx.notify();
                }
            }),
            cx.observe(&ra_roots_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::Settings {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.remote_access.roots_draft != text {
                    this.state.remote_access.roots_draft = text;
                    this.state.remote_access.error = None;
                    this.state.remote_access.notice = None;
                    cx.notify();
                }
            }),
            cx.observe(&update_repo_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::Settings {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if crate::update_view::sync_update_repo_draft_on_edit(
                    &mut this.update_repo_draft,
                    &mut this.update_repo_error,
                    &text,
                ) {
                    cx.notify();
                }
            }),
            cx.observe(&wf_tpl_name_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_wf_tpl_name_changed(text, cx);
            }),
            cx.observe(&wf_tpl_desc_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_wf_tpl_desc_changed(text, cx);
            }),
            cx.observe(&wf_run_name_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_wf_run_name_changed(text, cx);
            }),
            cx.observe(&wf_run_session_title_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_wf_run_session_title_changed(text, cx);
            }),
            cx.observe(&wf_run_input_title_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_wf_run_input_title_changed(text, cx);
            }),
            cx.observe(&wf_run_input_desc_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_wf_run_input_desc_changed(text, cx);
            }),
            cx.observe(&wf_step_title_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_wf_step_title_changed(text, cx);
            }),
            cx.observe(&wf_step_prompt_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_wf_step_prompt_changed(text, cx);
                this.sync_wf_step_mention_popup(cx);
            }),
            cx.observe(&wf_run_editor_workspace_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_wf_run_editor_workspace_changed(text, cx);
            }),
            cx.observe(&aut_name_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_automation_editor_text_changed(AutomationEditorField::Name, text, cx);
            }),
            cx.observe(&script_name_input, |this, input, cx| {
                this.state.scripts.form.name = input.read(cx).content().to_string();
                cx.notify();
            }),
            cx.observe(&script_command_input, |this, input, cx| {
                this.state.scripts.form.command = input.read(cx).content().to_string();
                cx.notify();
            }),
            cx.observe(&script_timeout_input, |this, input, cx| {
                this.state.scripts.form.timeout_secs_input = input.read(cx).content().to_string();
                cx.notify();
            }),
            cx.observe(&aut_once_datetime_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_automation_editor_text_changed(
                    AutomationEditorField::OnceDateTime,
                    text,
                    cx,
                );
            }),
            cx.observe(&aut_time_of_day_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_automation_editor_text_changed(
                    AutomationEditorField::TimeOfDay,
                    text,
                    cx,
                );
            }),
            cx.observe(&aut_days_of_month_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_automation_editor_text_changed(
                    AutomationEditorField::DaysOfMonth,
                    text,
                    cx,
                );
            }),
            cx.observe(&aut_interval_minutes_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_automation_editor_text_changed(
                    AutomationEditorField::IntervalMinutes,
                    text,
                    cx,
                );
            }),
            cx.observe(&aut_skip_date_from_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_automation_editor_text_changed(
                    AutomationEditorField::SkipDateFrom,
                    text,
                    cx,
                );
            }),
            cx.observe(&aut_skip_date_to_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_automation_editor_text_changed(
                    AutomationEditorField::SkipDateTo,
                    text,
                    cx,
                );
            }),
            cx.observe(&aut_prompt_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_automation_editor_text_changed(AutomationEditorField::Prompt, text, cx);
            }),
            cx.observe(&aut_input_title_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_automation_editor_text_changed(
                    AutomationEditorField::InputTitle,
                    text,
                    cx,
                );
            }),
            cx.observe(&aut_input_desc_input, |this, input, cx| {
                let text = input.read(cx).content().to_string();
                this.handle_automation_editor_text_changed(
                    AutomationEditorField::InputDescription,
                    text,
                    cx,
                );
            }),
            cx.observe(&composer, |this, input, cx| {
                this.handle_composer_content_changed(&input, cx);
                if this.state.workflows.attach.is_some() {
                    cx.notify();
                }
            }),
        ];

        let mut rx = acp_rx;
        let acp_pump_task = cx.spawn(async move |this, cx| {
            loop {
                let (batch, rx_back) = cx
                    .background_executor()
                    .spawn(async move {
                        let Ok(first) = rx.recv() else {
                            return (Vec::new(), rx);
                        };
                        let mut raw = vec![first];
                        while let Ok(next) = rx.try_recv() {
                            raw.push(next);
                        }
                        (coalesce_acp_events(raw), rx)
                    })
                    .await;
                rx = rx_back;
                if batch.is_empty() {
                    break;
                }
                if this
                    .update(cx, |view, cx| view.handle_acp_events(batch, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let server_ui_pump_task = server_handle.as_ref().map(|handle| {
            let mut ui_rx = handle.subscribe_ui_events();
            cx.spawn(async move |this, cx| {
                loop {
                    let (ev, rx_back) = cx
                        .background_executor()
                        .spawn(async move { (ui_rx.recv().ok(), ui_rx) })
                        .await;
                    ui_rx = rx_back;
                    let Some(ev) = ev else {
                        break;
                    };
                    if this
                        .update(cx, |view, cx| view.handle_server_ui_event(ev, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        });

        let initial_voice_settings = settings_store
            .as_ref()
            .and_then(|s| s.load_voice_settings().ok())
            .unwrap_or_default();
        let (voice_runtime, mut voice_rx) = DesktopVoiceRuntime::with_stt(
            Arc::new(MacOsSayBackend::new()),
            default_desktop_stt_backend(),
        );
        let voice_runtime = Arc::new(voice_runtime);
        let initial_stt_supported = voice_runtime.stt_supported();
        let initial_stt_permission = voice_runtime.stt_permission_status();
        voice_runtime.refresh_voices();
        let voice_event_pump_task = cx.spawn(async move |this, cx| {
            loop {
                let (ev, rx_back) = cx
                    .background_executor()
                    .spawn(async move { (voice_rx.recv().ok(), voice_rx) })
                    .await;
                voice_rx = rx_back;
                let Some(ev) = ev else {
                    break;
                };
                if this
                    .update(cx, |view, cx| view.handle_voice_runtime_event(ev, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let main_window_handle = window.window_handle();
        let initial_notif_settings = settings_store
            .as_ref()
            .and_then(|s| s.load_desktop_notification_settings().ok())
            .unwrap_or_default();
        let (notif_service, mut notif_rx) =
            DesktopNotificationService::new(default_desktop_notification_backend());
        let initial_notif_permission = notif_service.permission_status();
        let desktop_notifications = Arc::new(notif_service);
        let notif_event_pump_task = cx.spawn(async move |this, cx| {
            loop {
                let (action, rx_back) = cx
                    .background_executor()
                    .spawn(async move { (notif_rx.recv().ok(), notif_rx) })
                    .await;
                notif_rx = rx_back;
                let Some(action) = action else {
                    break;
                };
                if this
                    .update(cx, |view, cx| {
                        view.handle_desktop_notification_action(action, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let window_activation_sub = cx.observe_window_activation(window, |this, window, _cx| {
            if window.is_window_active() {
                this.desktop_notifications.refresh_permission();
            }
        });
        let update_event_pump_task = cx.spawn(async move |this, cx| {
            loop {
                let (ev, rx_back) = cx
                    .background_executor()
                    .spawn(async move { (update_event_rx.recv().ok(), update_event_rx) })
                    .await;
                update_event_rx = rx_back;
                let Some(ev) = ev else {
                    break;
                };
                if this
                    .update(cx, |view, cx| view.handle_update_background_event(ev, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let is_detached = detached_session_id.is_some();
        let update_auto_check_task = if !is_detached
            && update_state.settings.auto_check
            && update_state.effective_repo().is_some()
        {
            Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let _ = this.update(cx, |view, cx| {
                    if view.update_state.settings.auto_check {
                        view.trigger_update_check(false, cx);
                    }
                });
            }))
        } else {
            None
        };

        let access_urls = server_handle
            .as_ref()
            .map(|handle| handle.access_urls())
            .unwrap_or_default();
        let tunnel_state = server_handle
            .as_ref()
            .map(|handle| handle.tunnel_state())
            .unwrap_or(TunnelState::Stopped);
        let keep_awake_enabled = keep_awake.is_enabled();
        let mut state = state;
        if let Some(handle) = &server_handle {
            state.editors = handle.editors_snapshot();
            state.project_clone_jobs = handle.project_clone_jobs();
            state.default_workspace_dir = handle.default_workspace_dir();
            if let Some(gf) = handle.git_forge() {
                state.gitforge.apply_snapshot(gf.state_snapshot());
            }
        }
        state.hidden_projects =
            effective_hidden_projects_list(&paths, settings_store.as_deref()).unwrap_or_default();
        // Part 1 theme + shell layout + project appearance (spec §4.5/§4.6/§4.8).
        state.theme = theme::load_theme(settings_store.as_deref());
        state.shell_layout = shell_layout::load_shell_layout(settings_store.as_deref());
        state.sidebar_collapsed = state.shell_layout.sidebar_collapsed;
        state.project_appearance =
            crate::sidebar_view::load_project_appearance(settings_store.as_deref());
        state.expanded_project_ids =
            crate::sidebar_view::load_expanded_project_keys(settings_store.as_deref());
        state.voice = DesktopVoiceState::new(initial_voice_settings);
        state.voice.stt_supported = initial_stt_supported;
        state.voice.stt_permission = initial_stt_permission;
        state
            .voice
            .seed_from_snapshot(&state.snapshot.sessions, &[]);
        state.desktop_notifications =
            DesktopNotificationState::new(initial_notif_settings, initial_notif_permission);
        let last_voice_target = resolve_active_voice_target(&state);

        let mut view = Self {
            paths,
            state,
            acp,
            server_handle,
            server_status,
            keep_awake,
            settings_store,
            auto_approve,
            access_urls,
            tunnel_state,
            keep_awake_enabled,
            keep_awake_pending: false,
            auto_approve_pending: false,
            copied_url: None,
            composer,
            wizard_input,
            spotlight_input,
            rename_input,
            label_name_input,
            group_name_input,
            quote_edit_input,
            wf_checkpoint_note_input,
            feat_title_input,
            feat_req_input,
            feat_task_title_input,
            feat_task_desc_input,
            feat_checkpoint_note_input,
            wf_tpl_name_input,
            wf_tpl_desc_input,
            wf_run_name_input,
            wf_run_session_title_input,
            wf_run_input_title_input,
            wf_run_input_desc_input,
            wf_step_title_input,
            wf_step_prompt_input,
            wf_run_editor_workspace_input,
            wf_attach_search_input,
            aut_name_input,
            aut_once_datetime_input,
            aut_time_of_day_input,
            aut_days_of_month_input,
            aut_interval_minutes_input,
            aut_skip_date_from_input,
            aut_skip_date_to_input,
            aut_prompt_input,
            aut_input_title_input,
            aut_input_desc_input,
            script_name_input,
            script_command_input,
            script_timeout_input,
            ra_pin_input,
            ra_name_input,
            ra_port_input,
            ra_roots_input,
            update_repo_input,
            update_repo_draft: initial_update_repo_draft,
            update_repo_error: None,
            update_state,
            update_transport,
            update_event_tx,
            pm_create_name_input,
            pm_create_parent_input,
            pm_clone_url_input,
            pm_clone_parent_input,
            pm_clone_folder_input,
            pm_clone_token_input,
            pm_default_ws_input,
            gf_comment_input,
            gf_merge_message_input,
            gf_branch_search_input,
            gf_account_label_input,
            gf_account_base_url_input,
            gf_account_token_input,
            gf_remote_query_input,
            gf_create_repo_name_input,
            gf_create_repo_desc_input,
            ext_search_input,
            ext_name_input,
            ext_title_input,
            ext_desc_input,
            ext_body_input,
            ext_skills_input,
            ext_kv_key_input,
            ext_kv_val_input,
            model_search_input,
            active_wizard_perm_id: None,
            synced_wizard_target: None,
            synced_wf_checkpoint_key: None,
            expanded_perm_args: HashSet::new(),
            deciding_ls_perm_ids: HashSet::new(),
            _wizard_observe_subscription: wizard_observe_subscription,
            _spotlight_observe_subscription: spotlight_observe_subscription,
            _markdown_editor_observe_subscription: markdown_editor_observe_subscription,
            _wf_observe_subscriptions: wf_observe_subscriptions,
            _acp_pump_task: acp_pump_task,
            _server_ui_pump_task: server_ui_pump_task,
            _voice_event_pump_task: voice_event_pump_task,
            _notif_event_pump_task: notif_event_pump_task,
            _window_activation_sub: window_activation_sub,
            _update_event_pump_task: update_event_pump_task,
            _update_auto_check_task: update_auto_check_task,
            voice_runtime,
            desktop_notifications,
            main_window_handle,
            voice_req_seq: 0,
            voice_stt_starting: false,
            voice_stt_cancel_pending: false,
            voice_stt_ended_gen: 0,
            voice_stt_last_final_gen: 0,
            last_voice_target,
            voice_settings_modal_scroll: ScrollHandle::new(),
            focus_handle,
            focused_column: None,
            sidebar_nav_item: None,
            modal_previous_focus: None,
            sidebar_scroll: ScrollHandle::new(),
            spotlight_scroll: ScrollHandle::new(),
            spotlight_detail_scroll: ScrollHandle::new(),
            label_manager_scroll: ScrollHandle::new(),
            group_manager_scroll: ScrollHandle::new(),
            group_members_scroll: ScrollHandle::new(),
            attach_parent_scroll: ScrollHandle::new(),
            move_project_scroll: ScrollHandle::new(),
            gf_cherry_pick_scroll: ScrollHandle::new(),
            labels_popover_scroll: ScrollHandle::new(),
            group_popover_scroll: ScrollHandle::new(),
            wf_runs_scroll: ScrollHandle::new(),
            wf_run_detail_scroll: ScrollHandle::new(),
            wf_templates_scroll: ScrollHandle::new(),
            wf_modal_scroll: ScrollHandle::new(),
            feat_list_scroll: ScrollHandle::new(),
            feat_detail_scroll: ScrollHandle::new(),
            aut_schedules_scroll: ScrollHandle::new(),
            remote_access_scroll: ScrollHandle::new(),
            agent_model_list_scroll: ScrollHandle::new(),
            project_manager_scroll: ScrollHandle::new(),
            shortcuts_modal_scroll: ScrollHandle::new(),
            secondary_pane_scrolls: HashMap::new(),
            active_split_drag: None,
            column_drag: None,
            diff_split_drag: None,
            right_pane_tab: crate::shell_layout::RightPaneTab::Diff,
            right_pane_files_visible: false,
            markdown_panel: crate::markdown_panel_state::MarkdownPanelState::default(),
            markdown_panel_editor,
            markdown_comment_input,
            markdown_review_note_input,
            markdown_panel_scroll: ScrollHandle::new(),
            sidebar_popover: None,
            sidebar_project_remote_cache: HashMap::new(),
            inbox_view_switcher_open: false,
            inbox_view_switcher_anchor: Point::default(),
            inbox_view_switcher_scroll: ScrollHandle::new(),
            inbox_filter_open: false,
            inbox_filter_anchor: Point::default(),
            inbox_filter_scroll: ScrollHandle::new(),
            session_context_menu: None,
            session_lifecycle_popover: None,
            composer_plus_menu_open: false,
            composer_thread_menu_open: false,
            composer_draft_project_menu_open: false,
            header_popover_anchor: None,
            menu_nav_index: None,
            modal_nav_index: None,
            model_picker_nav_index: None,
            model_picker_scroll: ScrollHandle::new(),
            skill_picker_scroll: ScrollHandle::new(),
            draft_project_scroll: ScrollHandle::new(),
            toc_hovered_index: None,
            copied_feedback_key: None,
            copied_feedback_seq: 0,
            sidebar_transition: crate::motion::SidebarTransition::default(),
            last_window_w: 1280.0,
            chat_selection: None,
            text_layouts: crate::text_select::TextLayoutRegistry::default(),
            last_text_layout_session_id: None,
            inbox_list: ListState::new(0, ListAlignment::Top, px(240.0)),
            chat_list: new_chat_stream_list(0),
            draft_optimistic_list: new_chat_stream_list(1),
            chat_load_more_in_flight: false,
            chat_load_more_gen: 0,
            diff_list: ListState::new(0, ListAlignment::Top, px(240.0)),
            inbox_rows: Vec::new(),
            chat_rows: Vec::new(),
            diff_rows: Vec::new(),
            labels_by_id: HashMap::new(),
            groups_by_id: HashMap::new(),
            skills_generation: 0,
            subagent_load_generation: 0,
            subagent_load_in_flight: false,
            subagent_info_cache: HashMap::new(),
            subagent_error_is_stop_warning: false,
            subagent_error_from_stop: false,
            expanded_idle_subagents_sessions: HashSet::new(),
            expanded_finished_subagents_sessions: HashSet::new(),
            reload_in_flight: false,
            reload_queued: false,
            reload_clear_errors_pending: false,
            _subagent_poll_task: None,
            last_stream_flush_at: None,
            stream_flush_dirty: false,
            _stream_flush_task: None,
            wf_prompt_guard_in_flight: HashSet::new(),
            wf_queue_guard_in_flight: HashSet::new(),
            wf_attach_submit_in_flight: false,
            workflow_refresh_generation: 0,
            automation_refresh_generation: 0,
            feature_refresh_generation: 0,
            workspace_file_cache: Arc::new(WorkspaceFileCache::new()),
            detached_session_id: detached_session_id.clone(),
            detached_acp_txs: Vec::new(),
        };
        if let Some(target_sid) = detached_session_id {
            view.state.select_session(target_sid);
            view.state.chat_view_mode = ChatViewMode::Chat;
        }
        view.ensure_active_session_messages();
        view.ensure_visible_split_sessions_loaded();
        view.sync_secondary_pane_scrolls();
        view.rebuild_label_index();
        view.sync_inbox_list(true);
        view.sync_chat_list_reset();
        view.sync_composer_state(cx);
        view.sync_wizard_input_to_active_step(cx);
        view.sync_queued_sessions_to_server();
        view.request_skills_discovery(cx);
        view.sync_extensions_summary(cx);
        view.sync_subagent_polling(cx);
        view.refresh_workflows_from_engine(cx);
        view.refresh_automations_from_engine(cx);
        view.refresh_features_from_manager(cx);
        view.reload_scripts_from_store();
        view
    }

    /// Reloads the workspace snapshot from disk on the background executor, clears per-session turn errors,
    /// invalidates cached Git diffs, refreshes active session messages, rescans skills, and notifies UI.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.trigger_background_reload(true, cx);
        self.refresh_features_from_manager(cx);
    }

    pub(crate) fn trigger_background_reload(&mut self, clear_errors: bool, cx: &mut Context<Self>) {
        if clear_errors {
            self.flush_wizard_input_to_draft(cx);
            self.state.session_errors.clear();
            self.state.metadata_error = None;
            self.state.subagent_error = None;
            self.subagent_error_is_stop_warning = false;
            self.subagent_error_from_stop = false;
            self.state.invalidate_all_diffs();
            self.reload_clear_errors_pending = true;
        }
        if self.reload_in_flight {
            self.reload_queued = true;
            return;
        }

        self.reload_in_flight = true;
        let refresh_skills_and_diff = self.reload_clear_errors_pending;
        self.reload_clear_errors_pending = false;

        let paths = self.paths.clone();
        let store = self.settings_store.clone();
        let workflow_engine = self.server_handle.as_ref().map(|h| h.workflow_engine());
        let target_session_id = if self.state.new_session_draft.is_none() {
            self.state.selected_session_id.clone()
        } else {
            None
        };
        let now_ms = now_epoch_ms();
        let wf_generation = self.workflow_refresh_generation;

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let (meta, overrides) =
                        load_snapshot_and_overrides(&paths, store.as_deref(), now_ms)?;
                    let loaded_messages = target_session_id.as_deref().and_then(|sid| {
                        meta.snapshot
                            .sessions
                            .iter()
                            .find(|sess| sess.id == sid)
                            .map(|sess| {
                                (
                                    sid.to_string(),
                                    load_session_messages_with_store(
                                        &paths,
                                        sess,
                                        store.as_deref(),
                                    ),
                                )
                            })
                    });
                    let workflows_result = workflow_engine.map(|engine| {
                        let templates = engine.list_templates()?;
                        let runs =
                            engine.list_runs_for_state(MAX_FINISHED_WORKFLOW_RUNS_IN_STATE)?;
                        Ok::<_, WorkflowError>((templates, runs))
                    });
                    Ok::<_, agent_desk_core::models::CoreError>((
                        meta,
                        overrides,
                        loaded_messages,
                        workflows_result,
                    ))
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.finish_background_reload(result, refresh_skills_and_diff, wf_generation, cx);
            });
        })
        .detach();
    }

    #[allow(clippy::type_complexity)]
    fn finish_background_reload(
        &mut self,
        result: Result<
            (
                WorkspaceSnapshotWithMeta,
                Option<StateOverrides>,
                Option<(
                    String,
                    Result<Vec<ChatMessage>, agent_desk_core::models::CoreError>,
                )>,
                Option<
                    Result<
                        (
                            Vec<agent_desk_core::workflow::WorkflowTemplate>,
                            Vec<agent_desk_core::workflow::WorkflowRun>,
                        ),
                        WorkflowError,
                    >,
                >,
            ),
            agent_desk_core::models::CoreError,
        >,
        refresh_skills_and_diff: bool,
        wf_generation: u64,
        cx: &mut Context<Self>,
    ) {
        self.reload_in_flight = false;
        let prev_selected_id = self.state.selected_session_id.clone();
        let prev_chat_rows = self.chat_rows.clone();
        let prev_all_msgs: Vec<ChatMessage> = self.current_chat_messages_slice().to_vec();
        let prev_subagents: Vec<SubagentInfo> = self.current_chat_subagents_slice().to_vec();
        let prev_stopping = self.state.subagent_stopping_ids.clone();
        let prev_split_subs = self.active_split_subagent_ids();
        let prev_editing_label = self.state.label_form.editing_label_id.clone();
        let prev_editing_group = self.state.group_form.editing_group_id.clone();

        if let Some(handle) = &self.server_handle {
            merge_stopped_subagents_into_state(
                &mut self.state,
                Some(handle.active_stopped_subagents()),
            );
            self.access_urls = handle.access_urls();
            self.state.project_clone_jobs = handle.project_clone_jobs();
            self.state.default_workspace_dir = handle.default_workspace_dir();
            if let Some(gf) = handle.git_forge() {
                self.state.gitforge.apply_snapshot(gf.state_snapshot());
            }
        }
        self.state.hidden_projects =
            effective_hidden_projects_list(&self.paths, self.settings_store.as_deref())
                .unwrap_or_default();
        self.keep_awake_enabled = self.keep_awake.is_enabled();

        match result {
            Ok((meta, overrides, loaded_messages, workflows_result)) => {
                let now_ms = now_epoch_ms();
                self.state
                    .replace_snapshot_with_meta(meta, overrides.as_ref(), now_ms);
                let voice_target = resolve_active_voice_target(&self.state);
                let voice_perms: Vec<PendingPermissionInfo> =
                    self.state.pending_permissions.values().cloned().collect();
                let active_turn_ids: HashSet<String> =
                    self.state.streaming_turns.keys().cloned().collect();
                let planned_voice = self
                    .state
                    .voice
                    .plan_snapshot_diff_speech_with_active_turns(
                        &self.state.snapshot.sessions,
                        &voice_perms,
                        &self.state.session_errors,
                        voice_target.as_ref(),
                        &active_turn_ids,
                    );
                self.dispatch_planned_voice_speech(planned_voice);
                if let Some((loaded_sid, msg_res)) = loaded_messages
                    && self.state.selected_session_id.as_deref() == Some(loaded_sid.as_str())
                {
                    match msg_res {
                        Ok(messages) => self.state.set_messages(loaded_sid, messages),
                        Err(err) => {
                            self.state.load_error = Some(format!("{MSG_LOAD_ERR_PREFIX} {err}"));
                        }
                    }
                } else {
                    self.ensure_active_session_messages();
                }

                match resolve_background_workflow_reload(
                    workflows_result.is_some(),
                    wf_generation,
                    self.workflow_refresh_generation,
                ) {
                    BackgroundWorkflowReloadResolution::ApplyResult => {
                        if let Some(res) = workflows_result {
                            apply_workflow_engine_availability(&mut self.state.workflows, true);
                            match res {
                                Ok((templates, runs)) => {
                                    self.apply_replaced_workflows(templates, runs, cx);
                                }
                                Err(err) => {
                                    self.state.workflows.action_error =
                                        Some(format_workflow_error(&err));
                                }
                            }
                        }
                    }
                    BackgroundWorkflowReloadResolution::RefetchFromEngine => {
                        apply_workflow_engine_availability(&mut self.state.workflows, true);
                        self.refresh_workflows_from_engine(cx);
                    }
                    BackgroundWorkflowReloadResolution::MarkOffline => {
                        apply_workflow_engine_availability(&mut self.state.workflows, false);
                    }
                }
            }
            Err(err) => {
                self.state.load_error = Some(format!("Không thể tải workspace: {err}"));
                apply_workflow_engine_availability(
                    &mut self.state.workflows,
                    self.server_handle.is_some(),
                );
            }
        }

        self.expanded_perm_args
            .retain(|id| self.state.pending_permissions.contains_key(id));
        self.rebuild_label_index();
        self.reconcile_label_input_after_reload(prev_editing_label, cx);
        self.reconcile_group_input_after_reload(prev_editing_group, cx);
        self.refresh_spotlight_if_open();
        self.sync_inbox_list(refresh_skills_and_diff);

        let next_chat_rows = self.state.build_chat_rows();
        let next_all_msgs = self.current_chat_messages_slice();
        let next_subagents = self.current_chat_subagents_slice();
        let next_split_subs = self.active_split_subagent_ids();
        let prev_snap = ChatRowDiffSnap {
            msgs: &prev_all_msgs,
            subagents: &prev_subagents,
            stopping_ids: &prev_stopping,
            split_sub_ids: &prev_split_subs,
        };
        let next_snap = ChatRowDiffSnap {
            msgs: next_all_msgs,
            subagents: next_subagents,
            stopping_ids: &self.state.subagent_stopping_ids,
            split_sub_ids: &next_split_subs,
        };
        let selection_changed =
            prev_selected_id.as_deref() != self.state.selected_session_id.as_deref();
        if refresh_skills_and_diff || selection_changed {
            self.chat_rows = next_chat_rows;
            self.chat_list.reset(self.chat_rows.len());
        } else if let Some((range, count)) =
            compute_chat_list_splice(&prev_chat_rows, &prev_snap, &next_chat_rows, &next_snap)
        {
            self.chat_rows = next_chat_rows;
            self.chat_list.splice(range, count);
        }

        if refresh_skills_and_diff
            && should_load_diff_summary_for_mode(
                &self.state.chat_view_mode,
                self.state.new_session_draft.is_some(),
            )
        {
            if self.state.chat_view_mode == ChatViewMode::Diff {
                self.sync_diff_list(true);
            }
            if let Some(active_id) = self.state.selected_session_id.clone() {
                self.request_diff_summary_load(active_id, true, cx);
            }
        }
        if let ChatViewMode::Subagent {
            parent_session_id,
            subagent_id,
        } = self.state.chat_view_mode.clone()
            && !self.subagent_load_in_flight
        {
            self.request_subagent_messages_load(parent_session_id, subagent_id, false, cx);
        }

        self.sync_composer_state(cx);
        self.sync_wizard_input_to_active_step(cx);
        self.sync_workflow_checkpoint_note_input(cx);
        self.sync_queued_sessions_to_server();
        if refresh_skills_and_diff {
            self.request_skills_discovery(cx);
        }
        self.sync_subagent_polling(cx);
        self.refresh_automations_from_engine(cx);
        cx.notify();

        if self.reload_queued {
            self.reload_queued = false;
            self.trigger_background_reload(false, cx);
        }
    }

    pub(crate) fn sync_subagent_polling(&mut self, cx: &mut Context<Self>) {
        let should_poll = self.state.has_any_active_subagent_for_poll()
            || self.state.has_any_external_running_session_for_poll()
            || self.has_active_subagent_in_split_layout();
        if !should_poll {
            self._subagent_poll_task = None;
            return;
        }
        if self._subagent_poll_task.is_some() {
            return;
        }
        self._subagent_poll_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SUBAGENT_POLL_INTERVAL).await;
            let _ = this.update(cx, |view, cx| {
                view._subagent_poll_task = None;
                let still_poll = view.state.has_any_active_subagent_for_poll()
                    || view.state.has_any_external_running_session_for_poll()
                    || view.has_active_subagent_in_split_layout();
                if !still_poll {
                    return;
                }
                if !view.reload_in_flight {
                    view.trigger_background_reload(false, cx);
                }
                view.sync_subagent_polling(cx);
            });
        }));
    }

    fn handle_server_ui_event(&mut self, event: ServerUiEvent, cx: &mut Context<Self>) {
        match event {
            ServerUiEvent::KeepAwakeChanged(enabled) => {
                self.keep_awake_enabled = enabled;
                cx.notify();
            }
            ServerUiEvent::AccessUrlsUpdated(urls) => {
                self.access_urls = urls;
                cx.notify();
            }
            ServerUiEvent::TunnelStateChanged(next_state) => {
                self.tunnel_state = next_state;
                cx.notify();
            }
            ServerUiEvent::ServerStatusUpdated(status) => {
                self.server_status = status;
                cx.notify();
            }
            ServerUiEvent::AutoApproveChanged(cfg) => {
                self.state.auto_approve = cfg;
                cx.notify();
            }
            ServerUiEvent::HookPermissionRequested(info) => {
                let perm_copy = info.clone();
                let unknown = self.state.apply_hook_permission_requested(info);
                let root_id = perm_copy.effective_session_id().to_string();
                let project_name = self
                    .state
                    .snapshot
                    .sessions
                    .iter()
                    .find(|s| s.id == root_id)
                    .map(|s| s.project_name.clone())
                    .unwrap_or_default();
                let active_target = resolve_active_voice_target(&self.state);
                let sub_id = perm_copy
                    .parent_session_id
                    .as_deref()
                    .filter(|p| !p.trim().is_empty() && perm_copy.session_id != *p)
                    .map(|_| perm_copy.session_id.as_str());
                let is_active = active_target.is_some_and(|t| t.matches_event(&root_id, sub_id));
                let planned =
                    self.state
                        .voice
                        .plan_permission_speech(&perm_copy, &project_name, is_active);
                self.dispatch_planned_voice_speech(planned);
                let (notif_title, notif_project) = self.state.session_title_and_project(&root_id);
                let notif_event =
                    build_permission_notification_event(&perm_copy, &notif_title, &notif_project);
                self.maybe_deliver_desktop_notification(&notif_event, cx);
                self.sync_inbox_list(false);
                self.sync_wizard_input_to_active_step(cx);
                self.sync_subagent_polling(cx);
                if unknown {
                    self.trigger_background_reload(false, cx);
                } else {
                    cx.notify();
                }
            }
            ServerUiEvent::HookPermissionResolved { perm_id, .. } => {
                self.state.apply_hook_permission_resolved(&perm_id);
                self.expanded_perm_args.remove(&perm_id);
                self.deciding_ls_perm_ids.remove(&perm_id);
                self.sync_inbox_list(false);
                self.sync_wizard_input_to_active_step(cx);
                self.sync_subagent_polling(cx);
                cx.notify();
            }
            ServerUiEvent::ModelsCatalogUpdated { catalog, statuses } => {
                self.state
                    .apply_models_catalog_with_statuses(catalog, statuses);
                cx.notify();
            }
            ServerUiEvent::CodingAgentSettingsUpdated(settings) => {
                self.state.apply_coding_agent_settings(settings);
                cx.notify();
            }
            ServerUiEvent::CodingAgentQuotasUpdated(quotas) => {
                self.state.apply_coding_agent_quotas(quotas);
                cx.notify();
            }
            ServerUiEvent::ProjectCloneJobsUpdated(jobs) => {
                self.state.project_clone_jobs = jobs;
                cx.notify();
            }
            ServerUiEvent::EditorsUpdated(editors) => {
                self.state.editors = editors;
                cx.notify();
            }
            ServerUiEvent::GitForgeUpdated => {
                self.sync_gitforge_snapshot(cx);
                if self.state.chat_view_mode == ChatViewMode::PullRequests {
                    self.load_gitforge_prs(false, cx);
                }
            }
            ServerUiEvent::ExtensionsUpdated { skills_changed } => {
                self.sync_extensions_summary(cx);
                if self.state.chat_view_mode == ChatViewMode::Extensions {
                    self.load_extensions_snapshot(false, cx);
                }
                if skills_changed {
                    self.request_skills_discovery(cx);
                }
            }
            ServerUiEvent::WorkspaceMetadataChanged => {
                self.trigger_background_reload(false, cx);
                self.refresh_features_from_manager(cx);
                if let ChatViewMode::Subagent {
                    parent_session_id,
                    subagent_id,
                } = self.state.chat_view_mode.clone()
                {
                    self.request_subagent_messages_load(parent_session_id, subagent_id, false, cx);
                }
            }
            ServerUiEvent::AgentTurnNotify {
                session_id,
                error,
                summary,
            } => {
                let has_unprocessed_queued_followup =
                    self.state.streaming_turns.contains_key(&session_id)
                        && session_has_queued_prompts(&self.state, &session_id)
                        && !self.state.has_active_workflow_for_session(&session_id);
                if error.is_none()
                    && self
                        .state
                        .desktop_notifications
                        .consume_queued_done_suppression(
                            &session_id,
                            has_unprocessed_queued_followup,
                        )
                {
                    return;
                }
                let (session_title, project_name) =
                    self.state.session_title_and_project(&session_id);
                let notif_event = build_turn_notification_event(
                    &session_id,
                    &session_title,
                    &project_name,
                    error.as_deref(),
                    summary.as_deref(),
                );
                self.maybe_deliver_desktop_notification(&notif_event, cx);
            }
        }
    }

    fn maybe_deliver_desktop_notification(&self, event: &DesktopNotificationEvent, cx: &App) {
        if self.detached_session_id.is_some() {
            return;
        }
        let app_focused = cx.active_window().is_some();
        if let Some(payload) = plan_desktop_notification(
            &self.state.desktop_notifications.settings,
            event,
            app_focused,
        ) {
            self.desktop_notifications.deliver(payload);
        }
    }

    fn handle_desktop_notification_action(
        &mut self,
        action: DesktopNotificationAction,
        cx: &mut Context<Self>,
    ) {
        if let Some(session_id) = self.state.desktop_notifications.apply_action(&action) {
            cx.activate(true);
            let _ = self
                .main_window_handle
                .update(cx, |_, window, _| window.activate_window());
            self.close_active_modal_without_focus(cx);
            self.update_selection_and_notify(cx, move |state| {
                state.select_session_from_spotlight(&session_id);
            });
        } else {
            cx.notify();
        }
    }

    pub(crate) fn handle_update_desktop_notification_settings(
        &mut self,
        patch: DesktopNotificationSettingsPatch,
        cx: &mut Context<Self>,
    ) {
        let next = self.state.desktop_notifications.apply_patch(&patch);
        if let Some(store) = &self.settings_store {
            match store.save_desktop_notification_settings(&next) {
                Ok(()) => self.state.desktop_notifications.clear_save_error(),
                Err(err) => self.state.desktop_notifications.set_save_error(err),
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_send_test_desktop_notification(&mut self, cx: &mut Context<Self>) {
        let event = DesktopNotificationEvent::Test {
            timestamp_ms: now_epoch_ms(),
        };
        if let Some(payload) = plan_desktop_notification(
            &self.state.desktop_notifications.settings,
            &event,
            cx.active_window().is_some(),
        ) && self
            .state
            .desktop_notifications
            .prepare_test_notification_feedback()
        {
            self.desktop_notifications.deliver(payload);
        }
        cx.notify();
    }

    pub(crate) fn handle_request_desktop_notification_permission(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.state.desktop_notifications.last_error = None;
        self.state.desktop_notifications.last_notice = None;
        self.desktop_notifications.request_permission();
        cx.notify();
    }

    pub(crate) fn handle_open_macos_notification_settings(&mut self, cx: &mut Context<Self>) {
        match self.desktop_notifications.open_system_settings() {
            Ok(()) => {
                self.state.desktop_notifications.last_error = None;
            }
            Err(err) => {
                self.state.desktop_notifications.last_notice = None;
                self.state.desktop_notifications.last_error = Some(err);
            }
        }
        cx.notify();
    }

    pub(crate) fn copy_access_url(&mut self, url: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
        self.copied_url = Some(url.clone());
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1800))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.copied_url.as_deref() == Some(url.as_str()) {
                    view.copied_url = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn toggle_keep_awake(&mut self, cx: &mut Context<Self>) {
        if self.keep_awake_pending {
            return;
        }
        let next = !self.keep_awake_enabled;
        self.keep_awake_pending = true;
        cx.notify();

        let keep_awake = Arc::clone(&self.keep_awake);
        let store = self.settings_store.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { keep_awake.set_enabled_persisted(next, store.as_deref()) })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.keep_awake_pending = false;
                match result {
                    Ok(val) => {
                        view.keep_awake_enabled = val;
                        if view
                            .state
                            .load_error
                            .as_deref()
                            .is_some_and(|msg| msg.starts_with("Keep-Awake lỗi:"))
                        {
                            view.state.load_error = None;
                        }
                        if let Some(handle) = &view.server_handle {
                            handle.broadcast_keep_awake(val);
                        }
                    }
                    Err(err) => {
                        view.keep_awake_enabled = view.keep_awake.is_enabled();
                        view.state.load_error = Some(format!("Keep-Awake lỗi: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_auto_approve(
        &mut self,
        scope: AutoApproveScope,
        target: Option<String>,
        next_enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.auto_approve_pending {
            return;
        }
        self.auto_approve_pending = true;
        cx.notify();

        let auto_approve = Arc::clone(&self.auto_approve);
        let store = self.settings_store.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    auto_approve.set_scope_persisted(
                        scope,
                        target.as_deref(),
                        next_enabled,
                        store.as_deref(),
                    )
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.auto_approve_pending = false;
                match result {
                    Ok(cfg) => {
                        view.state.auto_approve = cfg.clone();
                        if view
                            .state
                            .load_error
                            .as_deref()
                            .is_some_and(|msg| msg.starts_with(AUTO_APPROVE_ERR_PREFIX))
                        {
                            view.state.load_error = None;
                        }
                        if let Some(handle) = &view.server_handle {
                            handle.broadcast_auto_approve(cfg.clone());
                        }
                        if next_enabled {
                            let session_projects = collect_session_projects(&view.state);
                            if let Some(handle) = view.server_handle.clone() {
                                let cfg_bg = cfg.clone();
                                cx.background_executor()
                                    .spawn(async move {
                                        let _ = handle
                                            .sweep_auto_approve_pending(&cfg_bg, &session_projects);
                                    })
                                    .detach();
                            } else {
                                let _ =
                                    view.acp.sweep_auto_approve_pending(&cfg, &session_projects);
                            }
                        }
                    }
                    Err(err) => {
                        view.state.auto_approve = view.auto_approve.snapshot();
                        view.state.load_error = Some(format!("{AUTO_APPROVE_ERR_PREFIX} {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Returns whether the right split pane (`Diff` or `Files`) is open for the active session.
    pub(crate) fn is_right_pane_open(&self) -> bool {
        if self.state.new_session_draft.is_some() {
            return false;
        }
        let Some(sess) = self.state.active_session() else {
            return false;
        };
        self.state.chat_view_mode == ChatViewMode::Diff
            || (self.right_pane_files_visible && self.markdown_panel.is_open_for_session(&sess.id))
    }

    /// Switches the right split pane to `tab` without discarding unsaved `Files` edits.
    pub(crate) fn select_right_pane_tab(
        &mut self,
        tab: crate::shell_layout::RightPaneTab,
        cx: &mut Context<Self>,
    ) {
        self.right_pane_tab = tab;
        match tab {
            crate::shell_layout::RightPaneTab::Diff => {
                self.right_pane_files_visible = false;
                if self.state.chat_view_mode == ChatViewMode::Diff {
                    cx.notify();
                } else {
                    self.handle_set_chat_view_mode(ChatViewMode::Diff, cx);
                }
            }
            crate::shell_layout::RightPaneTab::Files => {
                self.right_pane_files_visible = true;
                if self.state.chat_view_mode == ChatViewMode::Diff {
                    self.state.set_chat_view_mode(ChatViewMode::Chat);
                    self.sync_chat_list_reset();
                }
                let already_open = self
                    .state
                    .active_session()
                    .is_some_and(|s| self.markdown_panel.is_open_for_session(&s.id));
                if !already_open {
                    self.handle_toggle_files_panel(cx);
                } else {
                    cx.notify();
                }
            }
        }
    }

    /// Toggles the right split pane open (at its remembered tab) or closed.
    pub(crate) fn toggle_right_pane(&mut self, cx: &mut Context<Self>) {
        if self.is_right_pane_open() {
            self.right_pane_files_visible = false;
            if self.state.chat_view_mode == ChatViewMode::Diff {
                self.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
            } else {
                cx.notify();
            }
        } else {
            self.select_right_pane_tab(self.right_pane_tab, cx);
        }
    }

    /// Opens the first item waiting for user attention (`need you` badge).
    pub(crate) fn open_need_you_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = crate::inbox_state::collect_needs_approval_items(&self.state);
        if let Some(first) = items.into_iter().next() {
            self.handle_open_approval_item(first, window, cx);
        }
    }

    /// Toggles sidebar visibility, persists it in `ShellLayout`, and schedules a
    /// generation-guarded slide animation.
    /// When on the PR / MR screen, toggles the dedicated PR / MR repo sidebar independently.
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        match self.state.chat_view_mode {
            ChatViewMode::PullRequests => {
                self.state.gitforge.toggle_sidebar();
                cx.notify();
                return;
            }
            ChatViewMode::Extensions => {
                self.state.extensions.toggle_sidebar();
                cx.notify();
                return;
            }
            ChatViewMode::Features => {
                self.state.features.toggle_sidebar();
                cx.notify();
                return;
            }
            _ => {}
        }
        self.state.toggle_sidebar();
        self.state.shell_layout.sidebar_collapsed = self.state.sidebar_collapsed;
        self.persist_shell_layout();
        self.close_sidebar_popover(cx);
        self.close_inbox_overlays(cx);
        let sidebar_w = self
            .state
            .shell_layout
            .effective_widths(self.last_window_w)
            .0;
        let generation = if self.state.sidebar_collapsed {
            self.sidebar_transition.start_close(sidebar_w)
        } else {
            self.sidebar_transition.start_open(sidebar_w)
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(crate::motion::LAYOUT_MS))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.sidebar_transition.finish_if_current(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn trigger_copied_feedback(&mut self, key: String, cx: &mut Context<Self>) {
        self.copied_feedback_seq = self.copied_feedback_seq.saturating_add(1);
        let seq = self.copied_feedback_seq;
        self.copied_feedback_key = Some(key);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1800))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.copied_feedback_seq == seq {
                    view.copied_feedback_key = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Returns the root focus handle for keyboard dispatch.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    pub(crate) fn ensure_active_session_messages(&mut self) {
        ensure_active_session_messages_in(
            &self.paths,
            self.settings_store.as_deref(),
            &mut self.state,
        );
    }

    fn rebuild_label_index(&mut self) {
        self.labels_by_id = self
            .state
            .snapshot
            .labels
            .iter()
            .map(|label| (label.id.clone(), label.clone()))
            .collect();
        self.groups_by_id = self
            .state
            .snapshot
            .groups
            .iter()
            .map(|group| (group.id.clone(), group.clone()))
            .collect();
    }

    fn sync_queued_sessions_to_server(&self) {
        if let Some(handle) = &self.server_handle {
            handle.set_queued_sessions(self.state.queued_session_ids());
        }
    }

    pub(crate) fn capture_previous_focus(&mut self, window: &Window, cx: &App) {
        let Some(current) = window.focused(cx) else {
            return;
        };
        let modal_handles = [
            self.spotlight_input.read(cx).focus_handle(),
            self.rename_input.read(cx).focus_handle(),
            self.label_name_input.read(cx).focus_handle(),
            self.group_name_input.read(cx).focus_handle(),
            self.quote_edit_input.read(cx).focus_handle(),
            self.wf_tpl_name_input.read(cx).focus_handle(),
            self.feat_title_input.read(cx).focus_handle(),
            self.feat_req_input.read(cx).focus_handle(),
            self.feat_task_title_input.read(cx).focus_handle(),
            self.feat_task_desc_input.read(cx).focus_handle(),
            self.feat_checkpoint_note_input.read(cx).focus_handle(),
            self.wf_tpl_desc_input.read(cx).focus_handle(),
            self.wf_run_name_input.read(cx).focus_handle(),
            self.wf_run_session_title_input.read(cx).focus_handle(),
            self.wf_run_input_title_input.read(cx).focus_handle(),
            self.wf_run_input_desc_input.read(cx).focus_handle(),
            self.wf_step_title_input.read(cx).focus_handle(),
            self.wf_step_prompt_input.read(cx).focus_handle(),
            self.wf_run_editor_workspace_input.read(cx).focus_handle(),
            self.wf_attach_search_input.read(cx).focus_handle(),
            self.aut_name_input.read(cx).focus_handle(),
            self.aut_once_datetime_input.read(cx).focus_handle(),
            self.aut_time_of_day_input.read(cx).focus_handle(),
            self.aut_days_of_month_input.read(cx).focus_handle(),
            self.aut_interval_minutes_input.read(cx).focus_handle(),
            self.aut_skip_date_from_input.read(cx).focus_handle(),
            self.aut_skip_date_to_input.read(cx).focus_handle(),
            self.aut_prompt_input.read(cx).focus_handle(),
            self.aut_input_title_input.read(cx).focus_handle(),
            self.aut_input_desc_input.read(cx).focus_handle(),
            self.script_name_input.read(cx).focus_handle(),
            self.script_command_input.read(cx).focus_handle(),
            self.script_timeout_input.read(cx).focus_handle(),
            self.ra_pin_input.read(cx).focus_handle(),
            self.ra_name_input.read(cx).focus_handle(),
            self.ra_port_input.read(cx).focus_handle(),
            self.ra_roots_input.read(cx).focus_handle(),
            self.update_repo_input.read(cx).focus_handle(),
            self.pm_create_name_input.read(cx).focus_handle(),
            self.pm_create_parent_input.read(cx).focus_handle(),
            self.pm_clone_url_input.read(cx).focus_handle(),
            self.pm_clone_parent_input.read(cx).focus_handle(),
            self.pm_clone_folder_input.read(cx).focus_handle(),
            self.pm_clone_token_input.read(cx).focus_handle(),
            self.pm_default_ws_input.read(cx).focus_handle(),
            self.gf_comment_input.read(cx).focus_handle(),
            self.gf_merge_message_input.read(cx).focus_handle(),
            self.gf_branch_search_input.read(cx).focus_handle(),
            self.gf_account_label_input.read(cx).focus_handle(),
            self.gf_account_base_url_input.read(cx).focus_handle(),
            self.gf_account_token_input.read(cx).focus_handle(),
            self.gf_remote_query_input.read(cx).focus_handle(),
            self.ext_search_input.read(cx).focus_handle(),
            self.ext_name_input.read(cx).focus_handle(),
            self.ext_title_input.read(cx).focus_handle(),
            self.ext_desc_input.read(cx).focus_handle(),
            self.ext_body_input.read(cx).focus_handle(),
            self.ext_skills_input.read(cx).focus_handle(),
            self.ext_kv_key_input.read(cx).focus_handle(),
            self.ext_kv_val_input.read(cx).focus_handle(),
        ];
        if !modal_handles.contains(&&current) {
            self.modal_previous_focus = Some(current);
        }
    }

    pub(crate) fn restore_previous_focus(&mut self, window: &mut Window, cx: &App) {
        let composer_handle = self.composer.read(cx).focus_handle();
        let target = match self.modal_previous_focus.take() {
            Some(prev)
                if prev == *composer_handle
                    && (matches!(
                        self.state.chat_view_mode,
                        ChatViewMode::Workflows
                            | ChatViewMode::PullRequests
                            | ChatViewMode::Extensions
                            | ChatViewMode::Features
                    ) || !self.state.composer_eligibility().is_editable()) =>
            {
                self.focus_handle.clone()
            }
            Some(prev) => prev,
            None => self.focus_handle.clone(),
        };
        window.focus(&target);
    }

    fn reconcile_label_input_after_reload(
        &mut self,
        prev_editing_label: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if prev_editing_label.is_some()
            && self.state.label_form.editing_label_id.is_none()
            && self.state.active_modal == ActiveModal::LabelManager
        {
            self.state.label_form.color = None;
            self.label_name_input.update(cx, |input, cx| {
                input.restore_text(String::new(), cx);
            });
        }
    }

    fn reconcile_group_input_after_reload(
        &mut self,
        prev_editing_group: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if prev_editing_group.is_some()
            && self.state.group_form.editing_group_id.is_none()
            && matches!(self.state.active_modal, ActiveModal::GroupManager { .. })
        {
            self.state.group_form.member_session_ids.clear();
            self.group_name_input.update(cx, |input, cx| {
                input.restore_text(String::new(), cx);
            });
        }
    }

    pub(crate) fn refresh_spotlight_if_open(&mut self) {
        if self.state.active_modal == ActiveModal::Spotlight {
            let query = self.state.spotlight.query.clone();
            self.state.refresh_spotlight(
                self.keep_awake_enabled,
                self.state.auto_approve.global,
                query,
            );
            if let Some(ix) = self.state.spotlight.selected_row_index {
                self.spotlight_scroll.scroll_to_item(ix);
            }
        }
    }

    fn apply_metadata_reload(
        &mut self,
        meta: WorkspaceSnapshotWithMeta,
        overrides: Option<StateOverrides>,
        cx: &mut Context<Self>,
    ) {
        let prev_selected_id = self.state.selected_session_id.clone();
        let prev_chat_rows = self.chat_rows.clone();
        let prev_all_msgs = self.current_chat_messages_slice().to_vec();
        let prev_subagents = self.current_chat_subagents_slice().to_vec();
        let prev_stopping = self.state.subagent_stopping_ids.clone();
        let prev_split_subs = self.active_split_subagent_ids();
        let prev_editing_label = self.state.label_form.editing_label_id.clone();
        let prev_editing_group = self.state.group_form.editing_group_id.clone();
        let prev_selected_msgs = prev_selected_id
            .as_deref()
            .and_then(|sid| self.state.messages_by_session.get(sid).cloned());

        if let Some(handle) = &self.server_handle {
            merge_stopped_subagents_into_state(
                &mut self.state,
                Some(handle.active_stopped_subagents()),
            );
        }
        self.state
            .replace_snapshot_with_meta(meta, overrides.as_ref(), now_epoch_ms());
        self.state.sync_split_layout_with_selection(now_epoch_ms());
        self.expanded_perm_args
            .retain(|id| self.state.pending_permissions.contains_key(id));
        if let (Some(prev_id), Some(prev_msgs)) = (prev_selected_id.as_deref(), prev_selected_msgs)
            && self.state.selected_session_id.as_deref() == Some(prev_id)
        {
            self.state
                .messages_by_session
                .insert(prev_id.to_string(), prev_msgs);
        } else {
            self.ensure_active_session_messages();
        }
        self.ensure_visible_split_sessions_loaded();
        self.sync_secondary_pane_scrolls();

        self.rebuild_label_index();
        self.reconcile_label_input_after_reload(prev_editing_label, cx);
        self.reconcile_group_input_after_reload(prev_editing_group, cx);
        self.refresh_spotlight_if_open();
        self.sync_inbox_list(false);

        let next_chat_rows = self.state.build_chat_rows();
        let next_all_msgs = self.current_chat_messages_slice();
        let next_subagents = self.current_chat_subagents_slice();
        let next_split_subs = self.active_split_subagent_ids();
        let prev_snap = ChatRowDiffSnap {
            msgs: &prev_all_msgs,
            subagents: &prev_subagents,
            stopping_ids: &prev_stopping,
            split_sub_ids: &prev_split_subs,
        };
        let next_snap = ChatRowDiffSnap {
            msgs: next_all_msgs,
            subagents: next_subagents,
            stopping_ids: &self.state.subagent_stopping_ids,
            split_sub_ids: &next_split_subs,
        };
        if prev_selected_id.as_deref() != self.state.selected_session_id.as_deref() {
            self.chat_rows = next_chat_rows;
            self.chat_list.reset(self.chat_rows.len());
        } else if let Some((range, count)) =
            compute_chat_list_splice(&prev_chat_rows, &prev_snap, &next_chat_rows, &next_snap)
        {
            self.chat_rows = next_chat_rows;
            self.chat_list.splice(range, count);
        }

        if matches!(
            self.state.chat_view_mode,
            ChatViewMode::Diff | ChatViewMode::Chat
        ) {
            let selection_changed = prev_selected_id != self.state.selected_session_id;
            if self.state.chat_view_mode == ChatViewMode::Diff {
                self.sync_diff_list(selection_changed);
            }
            if selection_changed
                && self.state.new_session_draft.is_none()
                && let Some(active_id) = self.state.selected_session_id.clone()
            {
                self.request_diff_summary_load(active_id, false, cx);
            }
        }

        self.sync_composer_state(cx);
        self.sync_wizard_input_to_active_step(cx);
        self.sync_workflow_checkpoint_note_input(cx);
        self.sync_queued_sessions_to_server();
        self.sync_subagent_polling(cx);
    }

    fn sync_and_load_active_diff_if_needed(
        &mut self,
        prev_selected_id: Option<&str>,
        invalidated_session_id: Option<&str>,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let current_id = self.state.selected_session_id.clone();
        if should_refresh_diff_after_metadata_mutation(
            &self.state.chat_view_mode,
            self.state.new_session_draft.is_some(),
            prev_selected_id,
            current_id.as_deref(),
            invalidated_session_id,
        ) {
            self.sync_diff_list(true);
            if let Some(active_id) = current_id {
                self.request_diff_summary_load(active_id, force, cx);
            }
        }
    }

    fn run_metadata_mutation<F>(
        &mut self,
        mutate: F,
        on_success: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        on_error: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce(&SettingsStore, &WorkspacePaths, i64) -> Result<(), MetadataError>
            + Send
            + 'static,
    {
        if self.state.metadata_pending {
            return;
        }
        let Some(store) = self.settings_store.clone() else {
            self.state.metadata_error =
                Some("Không thể mở cơ sở dữ liệu state.db để lưu thay đổi.".to_string());
            on_error(self, cx);
            cx.notify();
            return;
        };

        self.state.metadata_pending = true;
        self.state.metadata_error = None;
        cx.notify();

        let paths = self.paths.clone();
        let now_ms = now_epoch_ms();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    mutate(&store, &paths, now_ms)?;
                    load_snapshot_and_overrides(&paths, Some(&store), now_ms)
                        .map_err(MetadataError::Core)
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                view.state.metadata_pending = false;
                match result {
                    Ok((snapshot, overrides)) => {
                        view.apply_metadata_reload(snapshot, overrides, cx);
                        on_success(view, window, cx);
                        if let Some(handle) = &view.server_handle {
                            handle.broadcast_resync();
                        }
                    }
                    Err(err) => {
                        view.state.metadata_error = Some(format_metadata_error(&err));
                        on_error(view, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn close_active_modal_without_focus(&mut self, cx: &mut Context<Self>) {
        if self.state.active_modal == ActiveModal::None {
            return;
        }
        self.modal_nav_index = None;
        self.state.close_modal();
        self.cleanup_step_attachment_draft_uploads(cx);
        self.spotlight_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.label_name_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.group_name_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.clear_workflow_modal_inputs(cx);
        self.clear_automation_modal_inputs(cx);
        self.state.remote_access.show_pin = false;
        self.state.remote_access.editing_workspace_dir = false;
        self.state.remote_access.show_add_git_account = false;
        self.state.shortcuts_modal.cancel_recording();
        self.state.shortcuts_modal.cancel_conflict();
        self.ra_pin_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.clear_project_manager_inputs(cx);
        self.clear_gitforge_sensitive_inputs(cx);
        self.sync_composer_state(cx);
    }

    pub(crate) fn close_active_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.active_modal == ActiveModal::None {
            return;
        }
        self.close_active_modal_without_focus(cx);
        self.restore_previous_focus(window, cx);
        cx.notify();
    }

    pub(crate) fn toggle_spotlight_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.active_modal == ActiveModal::Spotlight {
            self.close_active_modal(window, cx);
        } else {
            self.open_spotlight_modal(window, cx);
        }
    }

    pub(crate) fn open_spotlight_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_inbox_overlays(cx);
        self.close_sidebar_popover(cx);
        self.capture_previous_focus(window, cx);
        self.state.open_modal(ActiveModal::Spotlight);
        self.state
            .spotlight
            .set_type_filter(SpotlightTypeFilter::All);
        self.spotlight_input.update(cx, |input, cx| {
            input.set_capture_left_arrow(false);
            input.restore_text(String::new(), cx);
        });
        self.state
            .refresh_spotlight(self.keep_awake_enabled, self.state.auto_approve.global, "");
        if let Some(ix) = self.state.spotlight.selected_row_index {
            self.spotlight_scroll.scroll_to_item(ix);
        }
        let focus_handle = self.spotlight_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    fn sync_spotlight_input_pane_capture(&self, cx: &mut Context<Self>) {
        let capture_left = self.state.spotlight.active_pane == SpotlightPaneFocus::Actions;
        self.spotlight_input.update(cx, |input, _cx| {
            input.set_capture_left_arrow(capture_left);
        });
    }

    fn handle_spotlight_clear_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.active_modal != ActiveModal::Spotlight {
            return;
        }
        self.spotlight_input.update(cx, |input, cx| {
            input.set_capture_left_arrow(false);
            input.restore_text(String::new(), cx);
        });
        self.state
            .refresh_spotlight(self.keep_awake_enabled, self.state.auto_approve.global, "");
        if let Some(ix) = self.state.spotlight.selected_row_index {
            self.spotlight_scroll.scroll_to_item(ix);
        }
        let focus_handle = self.spotlight_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    fn handle_spotlight_type_filter(
        &mut self,
        filter: SpotlightTypeFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.active_modal != ActiveModal::Spotlight {
            return;
        }
        self.state.spotlight.set_type_filter(filter);
        self.sync_spotlight_input_pane_capture(cx);
        let q = self.state.spotlight.query.clone();
        self.state
            .refresh_spotlight(self.keep_awake_enabled, self.state.auto_approve.global, q);
        if let Some(ix) = self.state.spotlight.selected_row_index {
            self.spotlight_scroll.scroll_to_item(ix);
        }
        let focus_handle = self.spotlight_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    fn handle_spotlight_tab(&mut self, shift: bool, cx: &mut Context<Self>) {
        if self.state.active_modal != ActiveModal::Spotlight {
            return;
        }
        if shift || self.state.spotlight.active_pane == SpotlightPaneFocus::Actions {
            self.state.spotlight.focus_results_pane();
        } else if let Some(item) = self.state.active_spotlight_item() {
            let actions = build_spotlight_context_actions(&self.state, item);
            self.state.spotlight.focus_actions_pane_for(&actions);
        }
        self.sync_spotlight_input_pane_capture(cx);
        cx.notify();
    }

    fn handle_spotlight_right_at_end(&mut self, cx: &mut Context<Self>) {
        if self.state.active_modal != ActiveModal::Spotlight
            || self.state.spotlight.active_pane != SpotlightPaneFocus::Results
        {
            return;
        }
        if let Some(item) = self.state.active_spotlight_item() {
            let actions = build_spotlight_context_actions(&self.state, item);
            self.state.spotlight.focus_actions_pane_for(&actions);
            self.sync_spotlight_input_pane_capture(cx);
            cx.notify();
        }
    }

    fn handle_spotlight_left_from_actions(&mut self, cx: &mut Context<Self>) {
        if self.state.active_modal != ActiveModal::Spotlight
            || self.state.spotlight.active_pane != SpotlightPaneFocus::Actions
        {
            return;
        }
        self.state.spotlight.focus_results_pane();
        self.sync_spotlight_input_pane_capture(cx);
        cx.notify();
    }

    fn handle_spotlight_hover_row(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        if self.state.active_modal != ActiveModal::Spotlight {
            return;
        }
        if self.state.spotlight.highlight_row(row_ix) {
            self.sync_spotlight_input_pane_capture(cx);
            cx.notify();
        }
    }

    fn handle_spotlight_hover_action(&mut self, act_ix: usize, cx: &mut Context<Self>) {
        if self.state.active_modal != ActiveModal::Spotlight {
            return;
        }
        let Some(item) = self.state.active_spotlight_item().cloned() else {
            return;
        };
        let actions = build_spotlight_context_actions(&self.state, &item);
        if self.state.spotlight.highlight_action(act_ix, &actions) {
            self.sync_spotlight_input_pane_capture(cx);
            cx.notify();
        }
    }

    fn handle_spotlight_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.active_modal == ActiveModal::Spotlight
            && self.state.spotlight.active_pane == SpotlightPaneFocus::Actions
        {
            self.state.spotlight.focus_results_pane();
            self.sync_spotlight_input_pane_capture(cx);
            cx.notify();
            return;
        }
        self.close_active_modal(window, cx);
    }

    fn handle_spotlight_input_changed(
        &mut self,
        input: &Entity<ComposerView>,
        cx: &mut Context<Self>,
    ) {
        if self.state.active_modal != ActiveModal::Spotlight {
            return;
        }
        let query = input.read(cx).content().to_string();
        if self.state.spotlight.query == query {
            return;
        }
        self.state.refresh_spotlight(
            self.keep_awake_enabled,
            self.state.auto_approve.global,
            query,
        );
        self.sync_spotlight_input_pane_capture(cx);
        if let Some(ix) = self.state.spotlight.selected_row_index {
            self.spotlight_scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    fn handle_spotlight_navigate(&mut self, delta: i32, cx: &mut Context<Self>) {
        if self.state.active_modal != ActiveModal::Spotlight {
            return;
        }
        if self.state.spotlight.active_pane == SpotlightPaneFocus::Actions {
            if let Some(item) = self.state.active_spotlight_item().cloned() {
                let actions = build_spotlight_context_actions(&self.state, &item);
                self.state.spotlight.move_action_selection(delta, &actions);
            }
        } else {
            self.state.move_spotlight_selection(delta);
            self.state.spotlight.selected_action_index = 0;
            if let Some(ix) = self.state.spotlight.selected_row_index {
                self.spotlight_scroll.scroll_to_item(ix);
            }
        }
        cx.notify();
    }

    fn handle_spotlight_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.active_modal != ActiveModal::Spotlight {
            return;
        }
        let Some(item) = self.state.active_spotlight_item().cloned() else {
            return;
        };
        if self.state.spotlight.active_pane == SpotlightPaneFocus::Actions {
            let actions = build_spotlight_context_actions(&self.state, &item);
            if let Some(act) = actions
                .get(self.state.spotlight.selected_action_index)
                .filter(|a| !a.disabled)
                .cloned()
            {
                self.execute_spotlight_context_action(item, act.id, window, cx);
                return;
            }
        }
        self.execute_spotlight_item(item, window, cx);
    }

    fn execute_spotlight_context_action(
        &mut self,
        item: SpotlightItem,
        action_id: SpotlightContextActionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action_id {
            SpotlightContextActionId::OpenSession
            | SpotlightContextActionId::FilterProject
            | SpotlightContextActionId::FilterGroup
            | SpotlightContextActionId::FilterLabel
            | SpotlightContextActionId::RunPrimary => {
                self.execute_spotlight_item(item, window, cx);
            }
            SpotlightContextActionId::OpenInSplit => {
                if let SpotlightItemKind::Session { session_id, .. } = item.kind {
                    self.close_active_modal_without_focus(cx);
                    self.handle_open_session_in_split(session_id, SplitDirection::Column, cx);
                }
            }
            SpotlightContextActionId::SplitDown => {
                if let SpotlightItemKind::Session { session_id, .. } = item.kind {
                    self.close_active_modal_without_focus(cx);
                    self.handle_open_session_in_split(session_id, SplitDirection::Row, cx);
                }
            }
            SpotlightContextActionId::OpenInNewWindow => {
                if let SpotlightItemKind::Session { session_id, .. } = item.kind {
                    self.close_active_modal(window, cx);
                    self.open_session_in_new_window(session_id, cx);
                }
            }
            SpotlightContextActionId::TogglePin => {
                if let SpotlightItemKind::Session {
                    session_id,
                    is_pinned,
                    ..
                } = item.kind
                {
                    self.toggle_pin_from_spotlight(session_id, !is_pinned, window, cx);
                }
            }
            SpotlightContextActionId::NewSubSession => {
                if let SpotlightItemKind::Session { session_id, .. } = item.kind {
                    self.close_active_modal_without_focus(cx);
                    self.handle_begin_sub_session_draft(session_id, window, cx);
                }
            }
            SpotlightContextActionId::RenameSession => {
                if let SpotlightItemKind::Session { session_id, .. } = item.kind {
                    self.close_active_modal_without_focus(cx);
                    self.update_selection_and_notify(cx, move |state| {
                        state.select_session_from_spotlight(&session_id);
                    });
                    self.start_inline_rename(window, cx);
                }
            }
            SpotlightContextActionId::OpenProjectInEditor => {
                let ws_path = match &item.kind {
                    SpotlightItemKind::Session { session_id, .. } => self
                        .state
                        .snapshot
                        .sessions
                        .iter()
                        .find(|s| s.id == *session_id)
                        .map(|s| s.workspace_path.clone()),
                    SpotlightItemKind::Project { project_name, .. } => {
                        let key = project_name.trim().to_lowercase();
                        self.state
                            .snapshot
                            .projects
                            .iter()
                            .find(|p| {
                                p.name.trim().to_lowercase() == key && !p.path.trim().is_empty()
                            })
                            .map(|p| p.path.clone())
                            .or_else(|| {
                                self.state
                                    .snapshot
                                    .sessions
                                    .iter()
                                    .find(|s| {
                                        s.project_name.trim().to_lowercase() == key
                                            && !s.workspace_path.trim().is_empty()
                                    })
                                    .map(|s| s.workspace_path.clone())
                            })
                    }
                    _ => None,
                };
                self.close_active_modal(window, cx);
                if let Some(ws) = ws_path.filter(|w| !w.trim().is_empty()) {
                    self.handle_open_project_in_editor(ws, None, cx);
                }
            }
            SpotlightContextActionId::DeleteSession => {
                if let SpotlightItemKind::Session { session_id, .. } = item.kind {
                    self.close_active_modal_without_focus(cx);
                    self.open_delete_session_modal(session_id, window, cx);
                }
            }
            SpotlightContextActionId::NewSessionInProject => {
                if let SpotlightItemKind::Project { project_name, .. } = item.kind {
                    self.close_active_modal_without_focus(cx);
                    self.update_selection_and_notify(cx, move |state| {
                        state.select_project_from_spotlight(&project_name);
                    });
                    self.handle_begin_new_session_draft(window, cx);
                }
            }
            SpotlightContextActionId::ToggleProjectAutoApprove => {
                if let SpotlightItemKind::Project { project_name, .. } = item.kind {
                    let key = project_name.trim().to_lowercase();
                    let current = self
                        .state
                        .auto_approve
                        .projects
                        .get(&key)
                        .copied()
                        .unwrap_or(false);
                    self.toggle_auto_approve(
                        AutoApproveScope::Project,
                        Some(project_name),
                        !current,
                        cx,
                    );
                }
            }
            SpotlightContextActionId::NewSessionInGroup => {
                if let SpotlightItemKind::Group {
                    group_id,
                    project_name,
                } = item.kind
                {
                    self.close_active_modal_without_focus(cx);
                    let reveal_project = project_name.clone();
                    self.update_selection_and_notify(cx, move |state| {
                        state.select_group_from_spotlight(&group_id, &project_name);
                    });
                    self.sidebar_reveal_group_project(&reveal_project, cx);
                    self.handle_begin_new_session_draft(window, cx);
                }
            }
        }
    }

    fn execute_spotlight_item(
        &mut self,
        item: SpotlightItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item.kind {
            SpotlightItemKind::Session { session_id, .. } => {
                self.close_active_modal_without_focus(cx);
                self.update_selection_and_notify(cx, move |state| {
                    state.select_session_from_spotlight(&session_id);
                });
                self.modal_previous_focus = None;
                if self.state.composer_eligibility().is_editable() {
                    let composer_handle = self.composer.read(cx).focus_handle().clone();
                    window.focus(&composer_handle);
                } else {
                    window.focus(&self.focus_handle);
                }
            }
            SpotlightItemKind::Project { project_name, .. } => {
                self.close_active_modal_without_focus(cx);
                self.update_selection_and_notify(cx, move |state| {
                    state.select_project_from_spotlight(&project_name);
                });
                self.restore_previous_focus(window, cx);
            }
            SpotlightItemKind::Group {
                group_id,
                project_name,
            } => {
                self.close_active_modal_without_focus(cx);
                let reveal_project = project_name.clone();
                self.update_selection_and_notify(cx, move |state| {
                    state.select_group_from_spotlight(&group_id, &project_name);
                });
                self.sidebar_reveal_group_project(&reveal_project, cx);
                self.restore_previous_focus(window, cx);
            }
            SpotlightItemKind::Label { label_id, .. } => {
                self.close_active_modal_without_focus(cx);
                self.update_selection_and_notify(cx, move |state| {
                    state.select_label_from_spotlight(&label_id);
                });
                self.restore_previous_focus(window, cx);
            }
            SpotlightItemKind::Action { action } => {
                self.close_active_modal(window, cx);
                match action {
                    SpotlightActionKind::NewSession => {
                        self.handle_begin_new_session_draft(window, cx);
                    }
                    SpotlightActionKind::ReloadWorkspace => {
                        self.reload(cx);
                    }
                    SpotlightActionKind::ToggleSidebar => {
                        self.toggle_sidebar(cx);
                    }
                    SpotlightActionKind::ToggleKeepAwake => {
                        self.toggle_keep_awake(cx);
                    }
                    SpotlightActionKind::ToggleGlobalAutoApprove => {
                        let next = !self.state.auto_approve.global;
                        self.toggle_auto_approve(AutoApproveScope::Global, None, next, cx);
                    }
                    SpotlightActionKind::OpenRemoteAccess => {
                        self.open_remote_access_modal(window, cx);
                    }
                    SpotlightActionKind::OpenShortcuts => {
                        self.open_shortcuts_modal(ShortcutsModalTab::Help, window, cx);
                    }
                    SpotlightActionKind::OpenProjectManager => {
                        self.open_project_manager_modal(ProjectManagerTab::ImportLocal, window, cx);
                    }
                    SpotlightActionKind::CleanIdleProjects => {
                        self.handle_clean_idle_projects(cx);
                    }
                    SpotlightActionKind::OpenActiveProjectInEditor => {
                        if let Some(ws) = self
                            .state
                            .active_session()
                            .map(|s| s.workspace_path.clone())
                            .filter(|p| !p.trim().is_empty())
                        {
                            self.handle_open_project_in_editor(ws, None, cx);
                        }
                    }
                    SpotlightActionKind::OpenActiveProjectInFinder => {
                        if let Some(ws) = self
                            .state
                            .active_session()
                            .map(|s| s.workspace_path.clone())
                            .filter(|p| !p.trim().is_empty())
                        {
                            self.handle_open_folder(ws, cx);
                        }
                    }
                    SpotlightActionKind::OpenFeatures => {
                        self.close_active_modal_without_focus(cx);
                        self.modal_previous_focus = None;
                        self.handle_open_features(None, window, cx);
                    }
                    SpotlightActionKind::NewFeature => {
                        self.close_active_modal_without_focus(cx);
                        self.modal_previous_focus = None;
                        self.handle_open_features(None, window, cx);
                        self.open_new_feature_panel(cx);
                    }
                    SpotlightActionKind::OpenPullRequests => {
                        self.open_pull_requests_view(true, cx);
                    }
                    SpotlightActionKind::OpenGitAccounts => {
                        self.open_gitforge_accounts_modal(
                            crate::gitforge_state::GitForgeAccountsTab::Accounts,
                            window,
                            cx,
                        );
                    }
                    SpotlightActionKind::RefreshPullRequests => {
                        self.open_pull_requests_view(true, cx);
                    }
                    SpotlightActionKind::OpenExtensionsSubagents => {
                        self.open_extensions_view(
                            crate::extensions_state::ExtensionsTab::Subagents,
                            false,
                            cx,
                        );
                    }
                    SpotlightActionKind::OpenExtensionsSkills => {
                        self.open_extensions_view(
                            crate::extensions_state::ExtensionsTab::Skills,
                            false,
                            cx,
                        );
                    }
                    SpotlightActionKind::OpenExtensionsMcp => {
                        self.open_extensions_view(
                            crate::extensions_state::ExtensionsTab::Mcp,
                            false,
                            cx,
                        );
                    }
                    SpotlightActionKind::OpenExtensionsScripts => {
                        self.open_extensions_view(
                            crate::extensions_state::ExtensionsTab::Scripts,
                            false,
                            cx,
                        );
                    }
                    SpotlightActionKind::RescanExtensions => {
                        self.open_extensions_view(self.state.extensions.active_tab, true, cx);
                    }
                    SpotlightActionKind::ToggleVoiceMode => {
                        self.close_active_modal_without_focus(cx);
                        self.handle_toggle_voice_enabled(cx);
                        self.restore_previous_focus(window, cx);
                    }
                    SpotlightActionKind::ToggleVoiceListening => {
                        self.close_active_modal_without_focus(cx);
                        self.restore_previous_focus(window, cx);
                        match crate::voice_state::plan_spotlight_voice_toggle(
                            &self.state,
                            self.voice_stt_starting,
                        ) {
                            crate::voice_state::SpotlightVoiceTogglePlan::StopOrCancel => {
                                self.handle_toggle_voice_listening(
                                    crate::voice_state::VoiceSttOrigin::Chat,
                                    cx,
                                );
                            }
                            crate::voice_state::SpotlightVoiceTogglePlan::Hint(hint) => {
                                self.state.voice.set_status_hint(Some(hint.to_string()));
                                cx.notify();
                            }
                            crate::voice_state::SpotlightVoiceTogglePlan::Start(origin) => {
                                self.handle_toggle_voice_listening(origin, cx);
                            }
                        }
                    }
                    SpotlightActionKind::OpenVoiceSettings => {
                        self.close_active_modal_without_focus(cx);
                        self.open_voice_settings_modal(window, cx);
                    }
                    SpotlightActionKind::OpenScripts => {
                        self.close_active_modal_without_focus(cx);
                        self.open_scripts_modal(window, cx);
                    }
                    SpotlightActionKind::StopVoiceSpeaking => {
                        self.close_active_modal_without_focus(cx);
                        self.handle_stop_voice_speaking(cx);
                        self.restore_previous_focus(window, cx);
                    }
                    SpotlightActionKind::ReplayVoiceAnnouncement => {
                        self.close_active_modal_without_focus(cx);
                        self.handle_replay_voice_announcement(cx);
                        self.restore_previous_focus(window, cx);
                    }
                }
            }
            SpotlightItemKind::WorkflowTemplate { template_id } => {
                self.close_active_modal_without_focus(cx);
                self.open_workflow_run_modal(Some(template_id), None, window, cx);
                if self.state.active_modal == ActiveModal::None {
                    self.restore_previous_focus(window, cx);
                }
            }
            SpotlightItemKind::WorkflowRun { run_id, .. } => {
                self.close_active_modal_without_focus(cx);
                self.modal_previous_focus = None;
                self.handle_open_workflows(WorkflowTab::Runs, Some(run_id), window, cx);
            }
            SpotlightItemKind::AutomationJob { job_id, .. } => {
                self.close_active_modal_without_focus(cx);
                self.modal_previous_focus = None;
                self.state.automations.focused_job_id = Some(job_id.clone());
                self.state.automations.expanded_history_ids.insert(job_id);
                self.handle_open_workflows(WorkflowTab::Schedules, None, window, cx);
            }
            SpotlightItemKind::Feature { feature_id, .. } => {
                self.close_active_modal_without_focus(cx);
                self.modal_previous_focus = None;
                self.handle_open_features(Some(feature_id), window, cx);
            }
        }
    }

    fn toggle_pin_from_spotlight(
        &mut self,
        session_id: String,
        pinned: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing_pinned_at = self
            .state
            .snapshot
            .sessions
            .iter()
            .chain(self.state.synthetic_sessions.values())
            .find(|sess| sess.id == session_id)
            .and_then(|sess| sess.pinned_at_ms);
        self.mutate_session_pin(session_id, pinned, existing_pinned_at, true, window, cx);
    }

    pub(crate) fn mutate_session_pin(
        &mut self,
        session_id: String,
        pinned: bool,
        existing_pinned_at: Option<i64>,
        keep_spotlight_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_metadata_mutation(
            move |store, _paths, now_ms| {
                set_session_pin(store, &session_id, pinned, existing_pinned_at, now_ms).map(|_| ())
            },
            move |view, window, cx| {
                if keep_spotlight_focus && view.state.active_modal == ActiveModal::Spotlight {
                    let focus_handle = view.spotlight_input.read(cx).focus_handle().clone();
                    window.focus(&focus_handle);
                }
            },
            |_view, _cx| {},
            window,
            cx,
        );
    }

    pub(crate) fn open_label_manager_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.capture_previous_focus(window, cx);
        self.state.open_modal(ActiveModal::LabelManager);
        self.label_name_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        let focus_handle = self.label_name_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    fn start_edit_label(
        &mut self,
        label: SessionLabel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.label_form.start_edit(&label);
        self.state.metadata_error = None;
        self.label_name_input.update(cx, |input, cx| {
            input.restore_text(label.name, cx);
            input.select_all(cx);
        });
        let focus_handle = self.label_name_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    fn cancel_label_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.label_form.reset();
        self.state.metadata_error = None;
        self.label_name_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        let focus_handle = self.label_name_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    fn handle_label_input_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.active_modal != ActiveModal::LabelManager {
            return;
        }
        if self.state.label_form.editing_label_id.is_some() {
            self.cancel_label_edit(window, cx);
        } else if self.state.label_form.pending_delete_label_id.is_some() {
            self.state.label_form.cancel_delete();
            self.state.metadata_error = None;
            cx.notify();
        } else {
            self.close_active_modal(window, cx);
        }
    }

    fn submit_label_form(&mut self, raw_name: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.active_modal != ActiveModal::LabelManager
            || self.state.label_form.submitting
            || self.state.metadata_pending
        {
            return;
        }
        if raw_name.trim().is_empty() {
            self.state.metadata_error = Some("Tên nhãn không được để trống.".to_string());
            cx.notify();
            return;
        }
        let editing_id = self.state.label_form.editing_label_id.clone();
        let chosen_color = self.state.label_form.color.clone();
        self.state.label_form.submitting = true;

        self.run_metadata_mutation(
            move |store, paths, now_ms| match editing_id {
                Some(label_id) => {
                    let color = chosen_color.as_deref().unwrap_or("blue");
                    update_label(store, paths, &label_id, &raw_name, color, now_ms).map(|_| ())
                }
                None => create_label(store, paths, &raw_name, chosen_color.as_deref(), now_ms)
                    .map(|_| ()),
            },
            |view, window, cx| {
                view.state.label_form.reset();
                view.label_name_input.update(cx, |input, cx| {
                    input.restore_text(String::new(), cx);
                });
                if view.state.active_modal == ActiveModal::LabelManager {
                    let focus_handle = view.label_name_input.read(cx).focus_handle().clone();
                    window.focus(&focus_handle);
                }
            },
            |view, _cx| {
                view.state.label_form.submitting = false;
            },
            window,
            cx,
        );
    }

    fn confirm_delete_label(
        &mut self,
        label_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.active_modal != ActiveModal::LabelManager
            || self.state.label_form.submitting
            || self.state.metadata_pending
        {
            return;
        }
        self.state.label_form.submitting = true;
        let deleting_id = label_id.clone();
        self.run_metadata_mutation(
            move |store, paths, now_ms| delete_label(store, paths, &label_id, now_ms),
            move |view, _window, cx| {
                if view.state.label_form.editing_label_id.as_deref() == Some(deleting_id.as_str()) {
                    view.state.label_form.reset();
                    view.label_name_input.update(cx, |input, cx| {
                        input.restore_text(String::new(), cx);
                    });
                } else {
                    view.state.label_form.cancel_delete();
                    view.state.label_form.submitting = false;
                }
            },
            |view, _cx| {
                view.state.label_form.submitting = false;
            },
            window,
            cx,
        );
    }

    pub(crate) fn open_group_manager_modal(
        &mut self,
        project_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if project_id.trim().is_empty() {
            return;
        }
        self.capture_previous_focus(window, cx);
        self.state
            .open_modal(ActiveModal::GroupManager { project_id });
        self.group_name_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        let focus_handle = self.group_name_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    pub(crate) fn start_edit_group(
        &mut self,
        group: SessionGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.metadata_pending {
            return;
        }
        let member_ids: Vec<String> = self
            .state
            .snapshot
            .sessions
            .iter()
            .filter(|sess| {
                sess.parent_session_id.trim().is_empty() && sess.group_id.trim() == group.id
            })
            .map(|sess| sess.id.clone())
            .collect();
        self.state.group_form.start_edit(&group, member_ids);
        self.state.metadata_error = None;
        self.group_name_input.update(cx, |input, cx| {
            input.restore_text(group.name, cx);
            input.select_all(cx);
        });
        let focus_handle = self.group_name_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    fn cancel_group_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.metadata_pending {
            return;
        }
        self.state.group_form.reset();
        self.state.metadata_error = None;
        self.group_name_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        let focus_handle = self.group_name_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    fn handle_group_input_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.state.active_modal, ActiveModal::GroupManager { .. }) {
            return;
        }
        if self.state.group_form.editing_group_id.is_some() {
            self.cancel_group_edit(window, cx);
        } else if self.state.group_form.pending_delete_group_id.is_some() {
            self.state.group_form.cancel_delete();
            self.state.metadata_error = None;
            cx.notify();
        } else {
            self.close_active_modal(window, cx);
        }
    }

    fn submit_group_form(&mut self, raw_name: String, window: &mut Window, cx: &mut Context<Self>) {
        let ActiveModal::GroupManager { project_id } = self.state.active_modal.clone() else {
            return;
        };
        if self.state.metadata_pending {
            return;
        }
        if raw_name.trim().is_empty() {
            self.state.metadata_error = Some("Tên nhóm không được để trống.".to_string());
            cx.notify();
            return;
        }
        let editing_id = self.state.group_form.editing_group_id.clone();
        let member_ids: Vec<String> = self
            .state
            .group_form
            .member_session_ids
            .iter()
            .cloned()
            .collect();
        let snapshot_for_mut = self.state.snapshot.clone();

        self.run_metadata_mutation(
            move |store, _paths, now_ms| match editing_id {
                Some(group_id) => update_group_and_sessions(
                    store,
                    &snapshot_for_mut,
                    &group_id,
                    &raw_name,
                    &member_ids,
                    now_ms,
                )
                .map(|_| ()),
                None => create_group(
                    store,
                    &snapshot_for_mut,
                    &project_id,
                    &raw_name,
                    &member_ids,
                    now_ms,
                )
                .map(|_| ()),
            },
            |view, window, cx| {
                view.state.group_form.reset();
                view.group_name_input.update(cx, |input, cx| {
                    input.restore_text(String::new(), cx);
                });
                if matches!(view.state.active_modal, ActiveModal::GroupManager { .. }) {
                    let focus_handle = view.group_name_input.read(cx).focus_handle().clone();
                    window.focus(&focus_handle);
                }
            },
            |_view, _cx| {},
            window,
            cx,
        );
    }

    fn confirm_delete_group(
        &mut self,
        group_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.state.active_modal, ActiveModal::GroupManager { .. })
            || self.state.metadata_pending
        {
            return;
        }
        let snapshot_for_mut = self.state.snapshot.clone();
        let deleting_id = group_id.clone();
        self.run_metadata_mutation(
            move |store, _paths, now_ms| delete_group(store, &snapshot_for_mut, &group_id, now_ms),
            move |view, _window, cx| {
                if view.state.group_form.editing_group_id.as_deref() == Some(deleting_id.as_str()) {
                    view.state.group_form.reset();
                    view.group_name_input.update(cx, |input, cx| {
                        input.restore_text(String::new(), cx);
                    });
                } else {
                    view.state.group_form.cancel_delete();
                }
            },
            |_view, _cx| {},
            window,
            cx,
        );
    }

    pub(crate) fn mutate_session_group(
        &mut self,
        session_id: String,
        group_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snapshot_for_mut = self.state.snapshot.clone();
        self.run_metadata_mutation(
            move |store, _paths, now_ms| {
                set_session_group(
                    store,
                    &snapshot_for_mut,
                    &session_id,
                    group_id.as_deref(),
                    now_ms,
                )
                .map(|_| ())
            },
            |view, _window, _cx| {
                view.state.close_header_popover();
            },
            |_view, _cx| {},
            window,
            cx,
        );
    }

    pub(crate) fn open_attach_parent_modal(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        self.modal_nav_index = None;
        self.state
            .open_modal(ActiveModal::AttachParent { session_id });
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn mutate_session_parent(
        &mut self,
        child_id: String,
        parent_id: Option<String>,
        close_modal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snapshot_for_mut = self.state.snapshot.clone();
        let parent_for_expand = parent_id.clone();
        self.run_metadata_mutation(
            move |store, _paths, now_ms| {
                set_session_parent(
                    store,
                    &snapshot_for_mut,
                    &child_id,
                    parent_id.as_deref(),
                    now_ms,
                )
            },
            move |view, window, cx| {
                if let Some(pid) = parent_for_expand.as_deref() {
                    view.state.collapsed_parent_ids.remove(pid);
                }
                if close_modal {
                    view.close_active_modal(window, cx);
                }
            },
            |_view, _cx| {},
            window,
            cx,
        );
    }

    pub(crate) fn open_session_and_start_rename(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_selection_and_notify(cx, move |state| {
            state.select_session(session_id);
        });
        self.start_inline_rename(window, cx);
    }

    pub(crate) fn start_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.new_session_draft.is_some() {
            return;
        }
        let Some(sess) = self.state.active_session().cloned() else {
            return;
        };
        self.capture_previous_focus(window, cx);
        self.state.close_composer_pickers();
        self.state.close_header_popover();
        self.state.metadata_error = None;
        self.state.inline_rename = Some(InlineRenameState {
            session_id: sess.id,
            submitting: false,
        });
        self.rename_input.update(cx, |input, cx| {
            input.restore_text(sess.title, cx);
            input.select_all(cx);
        });
        let focus_handle = self.rename_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    pub(crate) fn cancel_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.inline_rename.is_none() {
            return;
        }
        self.state.inline_rename = None;
        self.state.metadata_error = None;
        self.rename_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.restore_previous_focus(window, cx);
        cx.notify();
    }

    pub(crate) fn submit_inline_rename(
        &mut self,
        raw_title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut rename) = self.state.inline_rename.clone() else {
            return;
        };
        if rename.submitting || self.state.metadata_pending {
            return;
        }
        rename.submitting = true;
        let sid = rename.session_id.clone();
        let sid_done = sid.clone();
        self.state.inline_rename = Some(rename);

        self.run_metadata_mutation(
            move |store, _paths, _now_ms| set_session_title(store, &sid, &raw_title),
            move |view, window, cx| {
                if view
                    .state
                    .inline_rename
                    .as_ref()
                    .is_some_and(|r| r.session_id == sid_done)
                {
                    view.state.inline_rename = None;
                    view.rename_input.update(cx, |input, cx| {
                        input.restore_text(String::new(), cx);
                    });
                    view.restore_previous_focus(window, cx);
                }
            },
            |view, _cx| {
                if let Some(rename) = &mut view.state.inline_rename {
                    rename.submitting = false;
                }
            },
            window,
            cx,
        );
    }

    pub(crate) fn open_session_lifecycle_popover(
        &mut self,
        session_id: String,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_context_menu = None;
        self.sidebar_popover = None;
        self.inbox_view_switcher_open = false;
        self.inbox_filter_open = false;
        self.state.close_header_popover();
        self.menu_nav_index = None;
        self.session_lifecycle_popover = Some(SessionLifecyclePopoverState { session_id, anchor });
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn close_session_lifecycle_popover(&mut self, cx: &mut Context<Self>) {
        if self.session_lifecycle_popover.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn render_session_lifecycle_popover(
        &self,
        pop_state: &SessionLifecyclePopoverState,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        use crate::ui_kit::{menu_divider, menu_item_row};

        let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let current = self
            .state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == pop_state.session_id)
            .and_then(|s| s.lifecycle_state);

        let est_height = if current.is_some() { 210.0 } else { 172.0 };
        let pop_w = 208.0f32;
        let vp = window.viewport_size();
        let vp_w = f32::from(vp.width);
        let vp_h = f32::from(vp.height);
        let pos_x = f32::from(pop_state.anchor.x)
            .min((vp_w - pop_w - 8.0).max(8.0))
            .max(8.0);
        let pos_y = f32::from(pop_state.anchor.y)
            .min((vp_h - est_height - 8.0).max(8.0))
            .max(8.0);

        let options = [
            SessionLifecycleState::Active,
            SessionLifecycleState::OnHold,
            SessionLifecycleState::Complete,
            SessionLifecycleState::Dropped,
        ];
        let mut list_col = div().flex().flex_col().gap(px(2.0));
        for (idx, lc) in options.into_iter().enumerate() {
            let raw_val = lifecycle_api_value(Some(lc));
            let title = lifecycle_label(Some(lc));
            let is_current = current == Some(lc);
            let sid = pop_state.session_id.clone();
            list_col = list_col.child(
                menu_item_row(
                    ("session-lifecycle-opt", idx),
                    None,
                    title,
                    false,
                    is_current,
                    is_current,
                    p,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    cx.stop_propagation();
                    this.session_lifecycle_popover = None;
                    this.mutate_session_lifecycle(sid.clone(), raw_val, window, cx);
                })),
            );
        }

        if current.is_some() {
            let reset_sid = pop_state.session_id.clone();
            list_col = list_col.child(menu_divider(p)).child(
                menu_item_row(
                    "session-lifecycle-clear-btn",
                    None,
                    "Clear state",
                    false,
                    false,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    cx.stop_propagation();
                    this.session_lifecycle_popover = None;
                    this.mutate_session_lifecycle(reset_sid.clone(), "", window, cx);
                })),
            );
        }

        let card = div()
            .id("session-lifecycle-popover-card")
            .absolute()
            .left(px(pos_x))
            .top(px(pos_y))
            .w(px(208.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.menu_border)
            .bg(p.menu_bg)
            .p(px(5.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(list_col);

        div()
            .id("session-lifecycle-popover-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.close_session_lifecycle_popover(cx);
                    cx.stop_propagation();
                }),
            )
            .child(card)
    }

    pub(crate) fn mutate_session_lifecycle(
        &mut self,
        session_id: String,
        raw_state: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_lifecycle_popover = None;
        self.state.close_header_popover();
        self.run_metadata_mutation(
            move |store, _paths, _now_ms| {
                set_session_lifecycle(store, &session_id, raw_state).map(|_| ())
            },
            |_view, _window, _cx| {},
            |_view, _cx| {},
            window,
            cx,
        );
    }

    pub(crate) fn toggle_session_label(
        &mut self,
        session_id: String,
        label_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current_labels) = self
            .state
            .snapshot
            .sessions
            .iter()
            .find(|sess| sess.id == session_id)
            .map(|sess| sess.label_ids.clone())
        else {
            return;
        };

        let mut next_labels = Vec::with_capacity(current_labels.len().saturating_add(1));
        let mut removed = false;
        for id in current_labels {
            if id == label_id {
                removed = true;
            } else if self.labels_by_id.contains_key(id.as_str()) {
                next_labels.push(id);
            }
        }
        if !removed {
            if next_labels.len() >= MAX_LABELS_PER_SESSION {
                self.state.metadata_error = Some(format!(
                    "Mỗi phiên chỉ được gắn tối đa {MAX_LABELS_PER_SESSION} nhãn."
                ));
                cx.notify();
                return;
            }
            next_labels.push(label_id);
        }

        self.run_metadata_mutation(
            move |store, paths, _now_ms| {
                set_session_labels(store, paths, &session_id, &next_labels).map(|_| ())
            },
            |_view, _window, _cx| {},
            |_view, _cx| {},
            window,
            cx,
        );
    }

    pub(crate) fn open_move_project_modal(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        self.modal_nav_index = None;
        self.state
            .open_modal(ActiveModal::MoveProject { session_id });
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn confirm_move_project(
        &mut self,
        session_id: String,
        project_id: String,
        workspace_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.metadata_pending {
            return;
        }
        if self.state.has_active_workflow_for_session(&session_id) {
            self.state.metadata_error = Some(format_metadata_error(&MetadataError::Conflict {
                code: "session_in_workflow",
                message: "Session is attached to an active workflow".to_string(),
            }));
            cx.notify();
            return;
        }
        let is_active = is_session_active_for_metadata(&self.state, &session_id);
        let has_queue = session_has_queued_prompts(&self.state, &session_id);
        let snapshot_for_move = self.state.snapshot.clone();
        let acp = Arc::clone(&self.acp);
        let workflow_engine = self.server_handle.as_ref().map(|h| h.workflow_engine());
        let sid_for_diff = session_id.clone();

        self.run_metadata_mutation(
            move |store, _paths, _now_ms| {
                if let Some(engine) = workflow_engine.as_ref()
                    && engine.has_active_run_for_session(&session_id)
                {
                    return Err(MetadataError::Conflict {
                        code: "session_in_workflow",
                        message: "Session is attached to an active workflow".to_string(),
                    });
                }
                set_session_project(
                    store,
                    &snapshot_for_move,
                    &session_id,
                    Some(&project_id),
                    Some(&workspace_path),
                    is_active,
                    has_queue,
                )?;
                let _ = acp.invalidate_idle_session(&session_id);
                Ok(())
            },
            move |view, window, cx| {
                view.state.invalidate_session_diff(&sid_for_diff);
                let current_selected_id = view.state.selected_session_id.clone();
                view.sync_and_load_active_diff_if_needed(
                    current_selected_id.as_deref(),
                    Some(&sid_for_diff),
                    true,
                    cx,
                );
                view.close_active_modal(window, cx);
            },
            |_view, _cx| {},
            window,
            cx,
        );
    }

    pub(crate) fn open_delete_session_modal(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        self.state
            .open_modal(ActiveModal::DeleteSessionConfirm { session_id });
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn confirm_delete_session(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.metadata_pending {
            return;
        }
        let state_has_wf = self.state.has_active_workflow_for_session(&session_id);
        let other_active = is_session_active_for_metadata(&self.state, &session_id);
        if let Some(code) = session_mutation_workflow_error_code(state_has_wf, None, other_active) {
            self.state.metadata_error = Some(format_metadata_error(&MetadataError::Conflict {
                code,
                message: "Cannot delete an active session".to_string(),
            }));
            cx.notify();
            return;
        }
        let Some(store) = self.settings_store.clone() else {
            self.state.metadata_error =
                Some("Không thể mở cơ sở dữ liệu state.db để lưu thay đổi.".to_string());
            cx.notify();
            return;
        };

        self.state.metadata_pending = true;
        self.state.metadata_error = None;
        cx.notify();

        let paths = self.paths.clone();
        let acp = Arc::clone(&self.acp);
        let auto_approve = Arc::clone(&self.auto_approve);
        let workflow_engine = self.server_handle.as_ref().map(|h| h.workflow_engine());
        let automation_engine = self.server_handle.as_ref().map(|h| h.automation_engine());
        let now_ms = now_epoch_ms();
        let sid = session_id;
        // Draft-upload attachments referenced only by this session's composer
        // chips or queued prompts become orphaned on delete — sweep them after
        // the metadata reload prunes the session state.
        let session_key = format!("session:{sid}");
        let removed_attachments: Vec<PromptAttachment> = self
            .state
            .attachments
            .items_for_key(&session_key)
            .iter()
            .filter_map(|item| item.attachment.clone())
            .chain(
                self.state
                    .queued_prompts
                    .get(&sid)
                    .into_iter()
                    .flatten()
                    .flat_map(|prompt| prompt.attachments.iter().cloned()),
            )
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if let Some(code) = session_mutation_workflow_error_code(
                        false,
                        workflow_engine
                            .as_ref()
                            .map(|engine| engine.has_active_run_for_session(&sid)),
                        false,
                    ) {
                        return Err(MetadataError::Conflict {
                            code,
                            message: "Session is attached to an active workflow".to_string(),
                        });
                    }
                    if let Some((has_automation, blocking_names)) = automation_engine
                        .as_ref()
                        .map(|engine| engine.has_active_automation_for_session(&sid))
                        && has_automation
                    {
                        return Err(MetadataError::Conflict {
                            code: "session_in_automation",
                            message: automation_session_delete_guard_message(&blocking_names),
                        });
                    }
                    delete_session(&store, &sid, false, now_ms)?;
                    let _ = delete_agent_session(&store, &sid);
                    let peer_ids =
                        delete_multi_agent_session_data(&store, &sid, now_ms).unwrap_or_default();
                    acp.unregister_primary_peers(&sid);
                    for peer_id in peer_ids {
                        let _ = acp.invalidate_idle_session(&peer_id);
                    }
                    let auto_approve_update = if auto_approve.snapshot().sessions.contains_key(&sid)
                    {
                        auto_approve
                            .set_scope_persisted(
                                AutoApproveScope::Session,
                                Some(&sid),
                                false,
                                Some(&store),
                            )
                            .ok()
                    } else {
                        None
                    };
                    let _ = acp.invalidate_idle_session(&sid);
                    let loaded = load_snapshot_and_overrides(&paths, Some(&store), now_ms)
                        .map_err(MetadataError::Core)?;
                    Ok::<_, MetadataError>((sid, loaded, auto_approve_update))
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                view.state.metadata_pending = false;
                match result {
                    Ok((deleted_sid, (snapshot, overrides), auto_approve_update)) => {
                        let prev_selected_id = view.state.selected_session_id.clone();
                        view.state.prune_deleted_session(&deleted_sid);
                        view.expanded_perm_args
                            .retain(|id| view.state.pending_permissions.contains_key(id));
                        view.apply_metadata_reload(snapshot, overrides, cx);
                        view.persist_split_layouts();
                        view.state.attachments.clear_key(&session_key);
                        view.cleanup_unreferenced_upload_attachments(&removed_attachments, cx);
                        view.sync_protected_attachment_ids();
                        view.sync_and_load_active_diff_if_needed(
                            prev_selected_id.as_deref(),
                            Some(&deleted_sid),
                            false,
                            cx,
                        );
                        view.spotlight_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.label_name_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.group_name_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.restore_previous_focus(window, cx);
                        if let Some(cfg) = auto_approve_update {
                            view.state.auto_approve = cfg.clone();
                            if let Some(handle) = &view.server_handle {
                                handle.broadcast_auto_approve(cfg);
                            }
                        }
                        if let Some(handle) = &view.server_handle {
                            handle.prune_deleted_session(&deleted_sid);
                            handle.broadcast_resync();
                        }
                    }
                    Err(err) => {
                        view.state.metadata_error = Some(format_metadata_error(&err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_root_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.handle_shortcuts_recording_key(&event.keystroke, cx) {
            cx.stop_propagation();
            return;
        }
        let focused_composing = self.all_text_inputs().into_iter().any(|input| {
            let view = input.read(cx);
            view.focus_handle().is_focused(window) && view.is_composing_ime()
        });
        let focused_input_has_selection = self.all_text_inputs().into_iter().any(|input| {
            let view = input.read(cx);
            view.focus_handle().is_focused(window) && !view.selected_text().is_empty()
        });
        let any_input_focused = self
            .all_text_inputs()
            .into_iter()
            .any(|input| input.read(cx).focus_handle().is_focused(window));
        let mods = event.keystroke.modifiers;
        // Cmd+C / Ctrl+C copies active chat text selection when no focused text input has its own selection.
        if crate::text_select::is_copy_shortcut(
            &event.keystroke.key,
            mods.platform,
            mods.control,
            mods.alt,
            mods.shift,
        ) && !focused_composing
            && !focused_input_has_selection
            && self.chat_selection.as_ref().is_some_and(|s| !s.is_empty())
            && self.copy_active_chat_selection(cx)
        {
            cx.stop_propagation();
            return;
        }
        // Shift+Arrow / Shift+Home / Shift+End / Shift+Alt+Arrow / Shift+Cmd+Arrow
        // extends the active chat text selection when no text input is focused.
        if !focused_composing
            && !any_input_focused
            && self.handle_chat_selection_nav_key(&event.keystroke, cx)
        {
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key == "escape"
            && !mods.platform
            && !mods.shift
            && !mods.control
            && !mods.alt
        {
            // Escape dismisses the independent image lightbox FIRST, without
            // touching `active_modal` / run editors / mention popups.
            if self.state.image_lightbox.is_some() && !focused_composing {
                self.close_image_lightbox(window, cx);
                cx.stop_propagation();
                return;
            }
            // Then the workflow step `@` mention popup (only reachable when the
            // step prompt input is not focused — it routes Escape itself via
            // `handle_wf_escape_or_close_modal`).
            if self
                .state
                .workflows
                .step_attachment_ui
                .mention_popup
                .should_capture_keys()
                && !focused_composing
            {
                self.dismiss_wf_step_mention_popup(cx);
                cx.stop_propagation();
                return;
            }
            // Floating overlays close on Escape BEFORE any modal in strict order:
            // composer plus menu -> session context menu -> inbox filter popover -> sidebar project menu.
            if !focused_composing {
                if self.chat_selection.is_some() {
                    self.clear_chat_text_selection(cx);
                    cx.stop_propagation();
                    return;
                }
                if self.composer_plus_menu_open
                    || self.composer_thread_menu_open
                    || self.composer_draft_project_menu_open
                    || self.state.agent_picker_open
                    || self.state.model_picker_open
                    || self.state.skill_picker_open
                    || self.state.prompt_mention_popup.is_open()
                    || self.state.workflows.attach_popover_open
                {
                    self.handle_close_composer_pickers(cx);
                    let handle = self.composer.read(cx).focus_handle().clone();
                    window.focus(&handle);
                    cx.stop_propagation();
                    return;
                }
                if self.state.chat_view_mode == ChatViewMode::Extensions {
                    if self.state.extensions.pending_delete.is_some() {
                        self.state.extensions.pending_delete = None;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if self.state.extensions.active_modal
                        != crate::extensions_state::ExtensionsModalKind::None
                    {
                        self.state.extensions.close_modal();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                }
                if self.inbox_view_switcher_open {
                    self.close_inbox_view_switcher(cx);
                    cx.stop_propagation();
                    return;
                }
                if self.session_lifecycle_popover.is_some() {
                    self.close_session_lifecycle_popover(cx);
                    cx.stop_propagation();
                    return;
                }
                match resolve_overlay_escape(
                    self.session_context_menu.is_some() || self.session_lifecycle_popover.is_some(),
                    self.inbox_filter_open,
                    self.sidebar_popover.is_some(),
                ) {
                    OverlayEscapeTarget::SessionMenu => {
                        self.close_session_context_menu(cx);
                        cx.stop_propagation();
                        return;
                    }
                    OverlayEscapeTarget::InboxFilter => {
                        self.close_inbox_filter_popover(cx);
                        cx.stop_propagation();
                        return;
                    }
                    OverlayEscapeTarget::SidebarPopover => {
                        self.close_sidebar_popover(cx);
                        cx.stop_propagation();
                        return;
                    }
                    OverlayEscapeTarget::None => {}
                }
            }
            if !focused_composing
                && self.state.active_modal == ActiveModal::None
                && self.state.inline_rename.is_none()
                && self.state.active_header_popover == ActiveHeaderPopover::None
                && !self.markdown_panel.is_open()
                && (self.state.voice.listening || self.voice_stt_starting)
            {
                self.cancel_voice_listening_and_auto_listen(cx);
                cx.stop_propagation();
                return;
            }
            match resolve_root_escape_action(
                focused_composing,
                &self.state.active_modal,
                self.state.inline_rename.is_some(),
                self.state.active_header_popover,
                &self.state.chat_view_mode,
            ) {
                RootEscapeAction::Ignore => {}
                RootEscapeAction::None => {
                    if self.markdown_panel.is_open() {
                        self.handle_close_markdown_panel(cx);
                        cx.stop_propagation();
                    } else if self.state.chat_view_mode == ChatViewMode::Workflows
                        && self.state.workflows.tab == WorkflowTab::Runs
                        && self.active_step_editor_target()
                            == Some(WorkflowStepEditorTarget::RunEditor)
                    {
                        self.handle_wf_run_editor_cancel(window, cx);
                        cx.stop_propagation();
                    } else if self.focused_column.take().is_some()
                        || self.sidebar_nav_item.take().is_some()
                    {
                        cx.notify();
                        cx.stop_propagation();
                    }
                }
                RootEscapeAction::CloseModal => {
                    self.close_active_modal(window, cx);
                    cx.stop_propagation();
                }
                RootEscapeAction::CancelInlineRename => {
                    self.cancel_inline_rename(window, cx);
                    cx.stop_propagation();
                }
                RootEscapeAction::CloseHeaderPopover => {
                    self.state.close_header_popover();
                    self.state.metadata_error = None;
                    self.menu_nav_index = None;
                    cx.notify();
                    cx.stop_propagation();
                }
                RootEscapeAction::CloseSubagent => {
                    self.handle_close_subagent(cx);
                    cx.stop_propagation();
                }
            }
            return;
        }

        if !focused_composing
            && (self.handle_active_modal_key_down(&event.keystroke, window, cx)
                || self.handle_open_menu_key_down(&event.keystroke, window, cx))
        {
            cx.stop_propagation();
            return;
        }

        let effective = resolve_effective_bindings(&self.state.shortcut_overrides);
        let text_input_focused = self.is_any_text_input_focused(window, cx);
        if let Some(action) = resolve_shortcut_dispatch(
            &event.keystroke,
            &effective,
            &self.state.active_modal,
            text_input_focused,
            focused_composing,
        ) {
            self.execute_shortcut_action(action, window, cx);
            cx.stop_propagation();
            return;
        }

        if !focused_composing
            && self.state.active_modal == ActiveModal::None
            && !text_input_focused
            && self.handle_focused_column_key_down(&event.keystroke, window, cx)
        {
            cx.stop_propagation();
        }
    }

    pub(crate) fn sync_inbox_list(&mut self, force_reset: bool) {
        let next_rows = self.state.build_inbox_rows();
        if force_reset || next_rows != self.inbox_rows {
            let count = next_rows.len();
            self.inbox_rows = next_rows;
            self.inbox_list.reset(count);
        }
    }

    fn begin_draft_submission(
        &mut self,
        prompt: String,
        attachments: Vec<PromptAttachment>,
        started_at_ms: i64,
    ) {
        self.state
            .begin_draft_submission(prompt, attachments, started_at_ms);
        self.draft_optimistic_list.reset(1);
    }

    pub(crate) fn sync_chat_list_reset(&mut self) {
        if self.last_text_layout_session_id != self.state.selected_session_id {
            self.text_layouts.clear();
            self.last_text_layout_session_id = self.state.selected_session_id.clone();
        }
        self.chat_load_more_in_flight = false;
        self.chat_load_more_gen = self.chat_load_more_gen.saturating_add(1);
        let next_rows = self.state.build_chat_rows();
        let count = next_rows.len();
        self.chat_rows = next_rows;
        self.chat_list.reset(count);
    }

    pub(crate) fn sync_diff_list(&mut self, force_reset: bool) {
        let next_rows = self.state.build_diff_rows();
        if force_reset || next_rows != self.diff_rows {
            let count = next_rows.len();
            self.diff_rows = next_rows;
            self.diff_list.reset(count);
        }
    }

    pub(crate) fn request_diff_summary_load(
        &mut self,
        session_id: String,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if !force
            && let Some(diff) = self.state.diff_by_session.get(&session_id)
            && (diff.summary.is_some() || diff.loading)
        {
            if self.state.selected_session_id.as_deref() == Some(session_id.as_str()) {
                self.sync_diff_list(false);
            }
            return;
        }

        let session = self
            .state
            .snapshot
            .sessions
            .iter()
            .find(|sess| sess.id == session_id)
            .cloned();

        let Some(session) = session.filter(|sess| !sess.workspace_path.trim().is_empty()) else {
            let generation = self.state.begin_diff_summary_load(&session_id);
            self.state.apply_diff_summary_result(
                &session_id,
                generation,
                Err("Phiên này chưa có đường dẫn workspace hợp lệ.".to_string()),
            );
            if self.state.selected_session_id.as_deref() == Some(session_id.as_str()) {
                self.sync_diff_list(false);
                cx.notify();
            }
            return;
        };

        let generation = self.state.begin_diff_summary_load(&session_id);
        if self.state.selected_session_id.as_deref() == Some(session_id.as_str()) {
            self.sync_diff_list(false);
            cx.notify();
        }

        let paths = self.paths.clone();
        let cached_messages = self.state.messages_by_session.get(&session_id).cloned();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let scope =
                        collect_session_diff_scope(&paths, &session, cached_messages.as_deref());
                    compute_workspace_diff_summary(
                        &session.id,
                        Path::new(&session.workspace_path),
                        None,
                        &scope,
                    )
                    .map_err(|err| err.to_string())
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view
                    .state
                    .apply_diff_summary_result(&session_id, generation, result)
                {
                    let paths_to_reload: Vec<String> = view
                        .state
                        .diff_by_session
                        .get(&session_id)
                        .and_then(|diff| {
                            let summary = diff.summary.as_ref()?;
                            let paths = summary
                                .files
                                .iter()
                                .filter(|file| {
                                    diff.expanded_files.contains(&file.path)
                                        && !file.is_binary
                                        && !diff.file_patches.contains_key(&file.path)
                                        && !diff.file_loading.contains(&file.path)
                                })
                                .map(|file| file.path.clone())
                                .collect();
                            Some(paths)
                        })
                        .unwrap_or_default();

                    for path in paths_to_reload {
                        view.request_diff_file_load(session_id.clone(), path, cx);
                    }
                    if view.state.selected_session_id.as_deref() == Some(session_id.as_str()) {
                        view.sync_diff_list(false);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn request_diff_file_load(&mut self, session_id: String, path: String, cx: &mut Context<Self>) {
        let Some(workspace_path) = self
            .state
            .snapshot
            .sessions
            .iter()
            .find(|sess| sess.id == session_id)
            .map(|sess| sess.workspace_path.clone())
            .filter(|ws| !ws.trim().is_empty())
        else {
            return;
        };

        let (old_path, committed_range) = {
            let Some(summary) = self
                .state
                .diff_by_session
                .get(&session_id)
                .and_then(|diff| diff.summary.as_ref())
            else {
                return;
            };
            let old_path = summary
                .files
                .iter()
                .find(|file| file.path == path)
                .map(|file| file.old_path.clone())
                .filter(|old| !old.is_empty());
            (old_path, summary.committed_range.clone())
        };

        let generation = self.state.begin_diff_file_load(&session_id, &path);
        if self.state.selected_session_id.as_deref() == Some(session_id.as_str()) {
            self.sync_diff_list(false);
            cx.notify();
        }

        let path_for_bg = path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    compute_workspace_file_diff(
                        Path::new(&workspace_path),
                        None,
                        &path_for_bg,
                        old_path.as_deref(),
                        committed_range.as_ref(),
                    )
                    .map_err(|err| err.to_string())
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view
                    .state
                    .apply_diff_file_result(&session_id, &path, generation, result)
                    && view.state.selected_session_id.as_deref() == Some(session_id.as_str())
                {
                    view.sync_diff_list(false);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn handle_set_chat_view_mode(&mut self, mode: ChatViewMode, cx: &mut Context<Self>) {
        if self.state.chat_view_mode == mode {
            return;
        }
        self.state.set_chat_view_mode(mode);
        self.sync_workflow_checkpoint_note_input(cx);
        self.sync_composer_state(cx);
        self.handle_voice_target_changed(cx);
        match &self.state.chat_view_mode {
            ChatViewMode::Chat | ChatViewMode::Subagent { .. } => {
                self.sync_chat_list_reset();
                if should_load_diff_summary_for_mode(
                    &self.state.chat_view_mode,
                    self.state.new_session_draft.is_some(),
                ) && let Some(active_id) = self.state.selected_session_id.clone()
                {
                    self.request_diff_summary_load(active_id, false, cx);
                }
                cx.notify();
            }
            ChatViewMode::Diff => {
                self.right_pane_files_visible = false;
                self.right_pane_tab = crate::shell_layout::RightPaneTab::Diff;
                self.sync_diff_list(true);
                if self.state.new_session_draft.is_none()
                    && let Some(active_id) = self.state.selected_session_id.clone()
                {
                    self.request_diff_summary_load(active_id, false, cx);
                }
                cx.notify();
            }
            ChatViewMode::Workflows => {
                self.refresh_workflows_from_engine(cx);
                cx.notify();
            }
            ChatViewMode::PullRequests => {
                self.sync_gitforge_snapshot(cx);
                self.load_gitforge_prs(false, cx);
                cx.notify();
            }
            ChatViewMode::Extensions => {
                self.sync_extensions_summary(cx);
                self.load_extensions_snapshot(false, cx);
                cx.notify();
            }
            ChatViewMode::Features => {
                self.refresh_features_from_manager(cx);
                cx.notify();
            }
        }
    }

    pub(crate) fn handle_set_diff_filter(&mut self, filter: DiffFilter, cx: &mut Context<Self>) {
        if self.state.set_diff_filter(filter) {
            self.sync_diff_list(true);
            cx.notify();
        }
    }

    pub(crate) fn handle_toggle_diff_file(&mut self, path: String, cx: &mut Context<Self>) {
        if self.state.new_session_draft.is_some() {
            return;
        }
        let Some(session_id) = self.state.selected_session_id.clone() else {
            return;
        };
        let needs_load = self.state.toggle_diff_file(&session_id, &path);
        if needs_load {
            self.request_diff_file_load(session_id, path, cx);
        } else {
            self.sync_diff_list(false);
            cx.notify();
        }
    }

    pub(crate) fn handle_retry_diff_file(&mut self, path: String, cx: &mut Context<Self>) {
        if self.state.new_session_draft.is_some() {
            return;
        }
        let Some(session_id) = self.state.selected_session_id.clone() else {
            return;
        };
        self.request_diff_file_load(session_id, path, cx);
    }

    pub(crate) fn request_skills_discovery(&mut self, cx: &mut Context<Self>) {
        self.skills_generation = self.skills_generation.saturating_add(1);
        let generation = self.skills_generation;
        let workspace_paths = collect_skill_workspace_paths(&self.state);
        let home_dir = std::env::var_os("HOME").map(PathBuf::from);
        let ext_mgr = self.server_handle.as_ref().and_then(|h| h.extensions());

        cx.spawn(async move |this, cx| {
            let skills = cx
                .background_executor()
                .spawn(async move {
                    let mut list = discover_installed_skills(home_dir.as_deref(), &workspace_paths);
                    if let Some(mgr) = ext_mgr {
                        mgr.attach_skill_model_bindings(&mut list);
                    }
                    list
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.skills_generation == generation {
                    view.state.set_installed_skills(skills);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn sync_composer_state(&mut self, cx: &mut Context<Self>) {
        let eligibility = self.state.composer_eligibility();
        let disabled = !eligibility.is_editable();
        if disabled {
            self.state.close_composer_pickers();
            self.clear_model_search_input(cx);
        }
        let draft_agent = self
            .state
            .new_session_draft
            .as_ref()
            .map(|draft| draft.agent_type.clone());
        let active_session_agent = draft_agent
            .is_none()
            .then(|| self.state.active_composer_agent_type());
        let placeholder = composer_placeholder(draft_agent, active_session_agent, &eligibility);
        if let Some(draft) = &self.state.new_session_draft {
            let ws = draft.workspace_path.clone();
            self.state.attachments.sync_new_draft_workspace(&ws);
        }
        let attachment_items = composer_attachment_items(&self.state);
        let allow_empty_submit = composer_allows_empty_submit(
            &attachment_items,
            self.state.workflows.attach.is_some(),
            self.state.active_pending_quote().is_some(),
        );
        self.composer.update(cx, |composer, cx| {
            composer.set_allow_empty_submit(allow_empty_submit);
            composer.set_disabled(disabled, placeholder, cx);
        });
        self.sync_protected_attachment_ids();
    }

    /// Pushes the set of upload attachment IDs referenced by composer drafts,
    /// queued prompts, workflow step drafts, and in-flight workflow submits to
    /// the embedded server so the orphan sweeper never deletes them.
    pub(crate) fn sync_protected_attachment_ids(&self) {
        let Some(handle) = &self.server_handle else {
            return;
        };
        handle.set_protected_attachment_ids(self.state.protected_attachment_upload_ids());
    }

    fn flush_streaming_tail_now(&mut self, cx: &mut Context<Self>) {
        self.stream_flush_dirty = false;
        self._stream_flush_task = None;
        self.last_stream_flush_at = Some(Instant::now());
        if matches!(self.chat_rows.last(), Some(ChatRow::StreamingTurn)) {
            let last = self.chat_rows.len().saturating_sub(1);
            self.chat_list.splice(last..last + 1, 1);
        } else if self.state.active_streaming_turn().is_some() {
            self.sync_chat_list_reset();
        }
        cx.notify();
    }

    fn schedule_streaming_tail_flush(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let due_immediately = self
            .last_stream_flush_at
            .is_none_or(|prev| now.duration_since(prev) >= STREAM_UI_FLUSH_INTERVAL);
        if due_immediately {
            self.flush_streaming_tail_now(cx);
            return;
        }
        self.stream_flush_dirty = true;
        if self._stream_flush_task.is_some() {
            return;
        }
        let remaining = self
            .last_stream_flush_at
            .map(|prev| STREAM_UI_FLUSH_INTERVAL.saturating_sub(now.duration_since(prev)))
            .unwrap_or(STREAM_UI_FLUSH_INTERVAL);
        self._stream_flush_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(remaining).await;
            let _ = this.update(cx, |view, cx| {
                view._stream_flush_task = None;
                if view.stream_flush_dirty {
                    view.flush_streaming_tail_now(cx);
                }
            });
        }));
    }

    fn handle_acp_events(&mut self, events: Vec<AcpEvent>, cx: &mut Context<Self>) {
        if !self.detached_acp_txs.is_empty() {
            self.detached_acp_txs
                .retain(|tx| events.iter().all(|ev| tx.send(ev.clone()).is_ok()));
        }
        let all_updates = !events.is_empty()
            && events
                .iter()
                .all(|ev| matches!(ev, AcpEvent::Update { .. }));
        if all_updates {
            let now_ms = now_epoch_ms();
            let mut active_tail_updated = false;
            for ev in events {
                let effect = self.state.apply_acp_event(ev, now_ms);
                if effect.chat_tail_updated {
                    active_tail_updated = true;
                }
            }
            if active_tail_updated {
                self.schedule_streaming_tail_flush(cx);
            }
            return;
        }

        // Non-update structural event: cancel any pending streaming throttle so
        // TurnCompleted / PermissionRequested / SessionCreated flush immediately.
        self.stream_flush_dirty = false;
        self._stream_flush_task = None;
        for ev in events {
            self.handle_acp_event(ev, cx);
        }
    }

    fn handle_acp_event(&mut self, event: AcpEvent, cx: &mut Context<Self>) {
        let created_session_id = match &event {
            AcpEvent::SessionCreated { session_id, .. } => Some(session_id.clone()),
            _ => None,
        };
        let started_session_id = match &event {
            AcpEvent::TurnStarted { session_id, .. } => Some(session_id.clone()),
            _ => None,
        };
        let completed_session_id = match &event {
            AcpEvent::TurnCompleted { session_id, .. } => Some(session_id.clone()),
            _ => None,
        };
        let completed_clean_session_id = match &event {
            AcpEvent::TurnCompleted {
                session_id,
                cancelled: false,
                error: None,
            } => Some(session_id.clone()),
            _ => None,
        };
        match &event {
            AcpEvent::TurnStarted { session_id, .. } => {
                self.state.voice.record_turn_started(session_id);
            }
            AcpEvent::PermissionResolved { perm_id, .. } => {
                self.expanded_perm_args.remove(perm_id);
            }
            AcpEvent::ProcessExited { .. } => {
                self.expanded_perm_args
                    .retain(|id| is_external_permission_id(id));
            }
            _ => {}
        }

        let captured_voice_turn = match &event {
            AcpEvent::TurnCompleted {
                session_id,
                cancelled,
                error,
            } => Some((
                session_id.clone(),
                *cancelled,
                error.clone(),
                self.state
                    .streaming_turns
                    .get(session_id)
                    .map(|t| t.assistant_text.clone()),
            )),
            _ => None,
        };
        let captured_voice_perm = match &event {
            AcpEvent::PermissionRequested(info) => Some(info.clone()),
            _ => None,
        };

        let now_ms = now_epoch_ms();
        if let Some(store) = self.settings_store.as_deref() {
            if let Some(sid) = created_session_id
                .as_deref()
                .or(started_session_id.as_deref())
            {
                let _ =
                    agent_desk_core::metadata::set_session_completed_at(store, sid, None, now_ms);
            } else if let Some(sid) = completed_clean_session_id.as_deref() {
                let _ = agent_desk_core::metadata::set_session_completed_at(
                    store,
                    sid,
                    Some(now_ms),
                    now_ms,
                );
            }
        }
        let prev_load_error = self.state.load_error.clone();
        let prev_selected_id_before_event = self.state.selected_session_id.clone();
        // Chips belonging to the draft that just became a session are consumed
        // by the create flow (uploads are Bound via the on_created callback).
        let draft_key_before_create = created_session_id
            .as_ref()
            .and_then(|_| current_attachment_draft_key(&self.state));
        let effect = self.state.apply_acp_event(event, now_ms);
        let queued_dispatched = effect.dispatch_next_queued.is_some();
        if let Some((sid, cancelled, err, assistant_text)) = captured_voice_turn {
            let sess = self
                .state
                .snapshot
                .sessions
                .iter()
                .find(|s| s.id == sid)
                .cloned();
            let active_target = resolve_active_voice_target(&self.state);
            let planned = self.state.voice.plan_turn_completed_speech(
                &sid,
                cancelled,
                err.as_deref(),
                assistant_text.as_deref(),
                sess.as_ref(),
                active_target.as_ref(),
            );
            self.dispatch_planned_voice_speech(planned);
            if !cancelled {
                if self.server_handle.is_some() {
                    if err.is_none()
                        && queued_dispatched
                        && !self.state.has_active_workflow_for_session(&sid)
                    {
                        self.state
                            .desktop_notifications
                            .record_queued_done_suppression(&sid);
                    }
                } else if err.is_some() || !queued_dispatched {
                    let (notif_title, notif_project) = self.state.session_title_and_project(&sid);
                    let notif_event = build_turn_notification_event(
                        &sid,
                        &notif_title,
                        &notif_project,
                        err.as_deref(),
                        assistant_text.as_deref(),
                    );
                    self.maybe_deliver_desktop_notification(&notif_event, cx);
                }
            }
        }
        if let Some(perm) = captured_voice_perm {
            let root_id = perm.effective_session_id().to_string();
            let project_name = self
                .state
                .snapshot
                .sessions
                .iter()
                .find(|s| s.id == root_id)
                .map(|s| s.project_name.clone())
                .unwrap_or_default();
            let active_target = resolve_active_voice_target(&self.state);
            let sub_id = perm
                .parent_session_id
                .as_deref()
                .filter(|p| !p.trim().is_empty() && perm.session_id != *p)
                .map(|_| perm.session_id.as_str());
            let is_active = active_target.is_some_and(|t| t.matches_event(&root_id, sub_id));
            let planned = self
                .state
                .voice
                .plan_permission_speech(&perm, &project_name, is_active);
            self.dispatch_planned_voice_speech(planned);
            let (notif_title, notif_project) = self.state.session_title_and_project(&root_id);
            let notif_event =
                build_permission_notification_event(&perm, &notif_title, &notif_project);
            self.maybe_deliver_desktop_notification(&notif_event, cx);
        }
        if let Some(key) = draft_key_before_create {
            self.state.attachments.clear_key(&key);
            self.sync_protected_attachment_ids();
        }

        if let Some(created_sid) = created_session_id {
            hydrate_created_session_in(
                &self.paths,
                self.settings_store.as_deref(),
                &mut self.state,
                &created_sid,
            );
            self.handle_voice_target_changed(cx);
        }

        let new_acp_load_error = if self.state.load_error != prev_load_error {
            self.state.load_error.clone()
        } else {
            None
        };

        if let Some(prompt) = effect.restore_prompt {
            self.composer.update(cx, |composer, cx| {
                composer.restore_text(prompt, cx);
            });
        }

        let mut chat_was_reset = false;
        let prev_selected_id = self.state.selected_session_id.clone();

        if effect.reload_workspace {
            let prev_reload_msgs = effect
                .reload_session_id
                .as_deref()
                .and_then(|sid| self.state.messages_by_session.get(sid).cloned());
            let prev_editing_label = self.state.label_form.editing_label_id.clone();
            let prev_editing_group = self.state.group_form.editing_group_id.clone();

            if let Some(handle) = &self.server_handle {
                merge_stopped_subagents_into_state(
                    &mut self.state,
                    Some(handle.active_stopped_subagents()),
                );
            }
            match load_snapshot_and_overrides(&self.paths, self.settings_store.as_deref(), now_ms) {
                Ok((meta, overrides)) => {
                    self.state
                        .replace_snapshot_with_meta(meta, overrides.as_ref(), now_ms);
                    if let Some(err) = new_acp_load_error {
                        self.state.load_error = Some(err);
                    }
                    if let (Some(sid), Some(prev_msgs)) =
                        (effect.reload_session_id.as_deref(), prev_reload_msgs)
                        && self
                            .state
                            .snapshot
                            .sessions
                            .iter()
                            .any(|sess| sess.id == sid)
                    {
                        self.state
                            .messages_by_session
                            .insert(sid.to_string(), prev_msgs);
                    }
                    self.rebuild_label_index();
                    self.reconcile_label_input_after_reload(prev_editing_label, cx);
                    self.reconcile_group_input_after_reload(prev_editing_group, cx);
                    self.ensure_active_session_messages();
                    self.sync_inbox_list(false);
                    self.sync_queued_sessions_to_server();
                }
                Err(err) => {
                    self.state.load_error = Some(format!("Không thể tải workspace: {err}"));
                }
            }
        }

        let mut reload_session_needs_chat_reset = false;
        if let Some(session_id) = effect.reload_session_id {
            if let Some(session) = self
                .state
                .snapshot
                .sessions
                .iter()
                .find(|sess| sess.id == session_id)
                .cloned()
            {
                let had_cached = self
                    .state
                    .messages_by_session
                    .get(&session_id)
                    .is_some_and(|msgs| !msgs.is_empty());
                match load_session_messages_with_store(
                    &self.paths,
                    &session,
                    self.settings_store.as_deref(),
                ) {
                    Ok(msgs) => {
                        if !msgs.is_empty() || !had_cached {
                            self.state.set_messages(session_id.clone(), msgs);
                        }
                    }
                    Err(_) => {
                        // Preserve any previously cached messages when disk transcript is not yet flushed.
                    }
                }
            }
            if self.state.new_session_draft.is_none()
                && self.state.selected_session_id.as_deref() == Some(session_id.as_str())
            {
                reload_session_needs_chat_reset = true;
            }
        }

        if let Some((sid, queued)) = effect.dispatch_next_queued {
            if let Some(handle) = self.server_handle.clone() {
                let queued_id = queued.id;
                self.state.requeue_prompt_front(&sid, queued);
                self.sync_queued_sessions_to_server();
                if self.wf_queue_guard_in_flight.insert(sid.clone()) {
                    let engine = handle.workflow_engine();
                    let sid_bg = sid.clone();
                    cx.spawn(async move |this, cx| {
                        let engine_active = cx
                            .background_executor()
                            .spawn(async move { engine.has_active_run_for_session(&sid_bg) })
                            .await;
                        let _ = this.update(cx, |view, cx| {
                            view.wf_queue_guard_in_flight.remove(&sid);
                            if should_retain_queued_prompt_on_workflow_guard(
                                view.state.has_active_workflow_for_session(&sid),
                                Some(engine_active),
                            ) {
                                view.refresh_workflows_from_engine(cx);
                                view.sync_queued_sessions_to_server();
                                cx.notify();
                                return;
                            }
                            if !view.state.is_local_turn_active(&sid)
                                && let Some(q) =
                                    view.state.take_queued_prompt_by_id(&sid, queued_id)
                            {
                                view.dispatch_queued_prompt_to_acp(sid, q, now_epoch_ms(), cx);
                            }
                        });
                    })
                    .detach();
                }
            } else if should_retain_queued_prompt_on_workflow_guard(
                self.state.has_active_workflow_for_session(&sid),
                None,
            ) {
                self.state.requeue_prompt_front(&sid, queued);
                self.sync_queued_sessions_to_server();
            } else {
                chat_was_reset = self.dispatch_queued_prompt_to_acp(sid, queued, now_ms, cx);
            }
        }

        if (reload_session_needs_chat_reset || effect.chat_reset) && !chat_was_reset {
            self.sync_chat_list_reset();
            chat_was_reset = true;
        }

        if effect.reload_workspace && !chat_was_reset && !effect.chat_tail_updated {
            let next_rows = self.state.build_chat_rows();
            if should_reset_chat_after_reload(
                prev_selected_id.as_deref(),
                self.state.selected_session_id.as_deref(),
                &self.chat_rows,
                &next_rows,
            ) {
                self.chat_rows = next_rows;
                self.chat_list.reset(self.chat_rows.len());
                chat_was_reset = true;
            }
        }

        if effect.chat_tail_updated && !chat_was_reset {
            if matches!(self.chat_rows.last(), Some(ChatRow::StreamingTurn)) {
                let last = self.chat_rows.len().saturating_sub(1);
                self.chat_list.splice(last..last + 1, 1);
            } else {
                self.sync_chat_list_reset();
            }
        }

        if effect.inbox_changed {
            self.sync_inbox_list(false);
        }

        if should_refresh_diff_after_acp_event(
            &self.state.chat_view_mode,
            prev_selected_id_before_event.as_deref(),
            self.state.selected_session_id.as_deref(),
            completed_session_id.as_deref(),
        ) {
            let selection_changed = prev_selected_id_before_event != self.state.selected_session_id;
            self.sync_diff_list(selection_changed);
            if self.state.new_session_draft.is_none()
                && let Some(active_id) = self.state.selected_session_id.clone()
            {
                self.request_diff_summary_load(active_id, false, cx);
            }
        }

        self.expanded_perm_args
            .retain(|id| self.state.pending_permissions.contains_key(id));

        self.refresh_spotlight_if_open();
        self.sync_composer_state(cx);
        self.sync_wizard_input_to_active_step(cx);
        self.sync_subagent_polling(cx);
        cx.notify();
    }

    pub(crate) fn handle_set_draft_agent_type(&mut self, agent: AgentType, cx: &mut Context<Self>) {
        let supported = agent_supports_images(&agent);
        let model_locked = agent_model_locked(&agent);
        self.state.set_draft_agent_type(agent);
        if model_locked {
            self.state.draft_selected_model = None;
            self.state.model_picker_open = false;
            self.clear_model_search_input(cx);
        }
        if !supported && let Some(key) = current_attachment_draft_key(&self.state) {
            let image_ids: Vec<u64> = self
                .state
                .attachments
                .items_for_key(&key)
                .iter()
                .filter(|item| item.is_image)
                .map(|item| item.client_id)
                .collect();
            let mut removed = Vec::new();
            for id in image_ids {
                if let Some(item) = self.state.attachments.remove_item(&key, id)
                    && let Some(att) = item.attachment
                {
                    removed.push(att);
                }
            }
            if !removed.is_empty() {
                self.cleanup_unreferenced_upload_attachments(&removed, cx);
            }
        }
        self.state.load_error = None;
        self.sync_composer_state(cx);
        cx.notify();
    }

    pub(crate) fn handle_begin_new_session_draft(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .state
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| draft.submitting)
        {
            let focus_handle = self.composer.read(cx).focus_handle().clone();
            window.focus(&focus_handle);
            return;
        }
        self.flush_wizard_input_to_draft(cx);
        match self.state.begin_new_session_draft() {
            Ok(()) => {
                self.state.load_error = None;
                self.sync_composer_state(cx);
                self.sync_wizard_input_to_active_step(cx);
                self.handle_voice_target_changed(cx);
                let focus_handle = self.composer.read(cx).focus_handle().clone();
                window.focus(&focus_handle);
            }
            Err(msg) => {
                self.state.load_error = Some(msg);
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_begin_new_session_draft_for_project(
        &mut self,
        project_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .state
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| draft.submitting)
        {
            let focus_handle = self.composer.read(cx).focus_handle().clone();
            window.focus(&focus_handle);
            return;
        }
        self.flush_wizard_input_to_draft(cx);
        match self.state.begin_new_session_draft_for_project(project_name) {
            Ok(()) => {
                self.state.load_error = None;
                self.sync_composer_state(cx);
                self.sync_wizard_input_to_active_step(cx);
                self.handle_voice_target_changed(cx);
                let focus_handle = self.composer.read(cx).focus_handle().clone();
                window.focus(&focus_handle);
            }
            Err(msg) => {
                self.state.load_error = Some(msg);
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_begin_new_session_draft_for_group(
        &mut self,
        project_name: &str,
        group_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .state
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| draft.submitting)
        {
            let focus_handle = self.composer.read(cx).focus_handle().clone();
            window.focus(&focus_handle);
            return;
        }
        self.flush_wizard_input_to_draft(cx);
        match self
            .state
            .begin_new_session_draft_for_group(project_name, group_id)
        {
            Ok(()) => {
                self.state.load_error = None;
                self.sync_composer_state(cx);
                self.sync_wizard_input_to_active_step(cx);
                self.handle_voice_target_changed(cx);
                let focus_handle = self.composer.read(cx).focus_handle().clone();
                window.focus(&focus_handle);
            }
            Err(msg) => {
                self.state.load_error = Some(msg);
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_begin_sub_session_draft(
        &mut self,
        parent_session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .state
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| draft.submitting)
        {
            let focus_handle = self.composer.read(cx).focus_handle().clone();
            window.focus(&focus_handle);
            return;
        }
        self.flush_wizard_input_to_draft(cx);
        if self.state.begin_sub_session_draft(&parent_session_id) {
            self.sync_composer_state(cx);
            self.sync_wizard_input_to_active_step(cx);
            self.handle_voice_target_changed(cx);
            let focus_handle = self.composer.read(cx).focus_handle().clone();
            window.focus(&focus_handle);
        } else {
            self.state.load_error =
                Some("Không thể tạo phiên con cho phiên không có workspace hợp lệ.".to_string());
        }
        cx.notify();
    }

    pub(crate) fn handle_begin_branch_session_draft(
        &mut self,
        source_session_id: String,
        step_index: i64,
        preview_snippet: String,
        snapshot_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .state
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| draft.submitting)
        {
            let focus_handle = self.composer.read(cx).focus_handle().clone();
            window.focus(&focus_handle);
            return;
        }
        self.flush_wizard_input_to_draft(cx);
        if self.state.begin_branch_session_draft(
            &source_session_id,
            step_index,
            preview_snippet,
            snapshot_count,
        ) {
            self.sync_composer_state(cx);
            self.sync_wizard_input_to_active_step(cx);
            self.handle_voice_target_changed(cx);
            let focus_handle = self.composer.read(cx).focus_handle().clone();
            window.focus(&focus_handle);
        } else {
            self.state.load_error = Some(
                "Không thể rẽ nhánh từ tin nhắn này (thiếu lịch sử hoặc workspace hợp lệ)."
                    .to_string(),
            );
        }
        cx.notify();
    }

    pub(crate) fn handle_cancel_new_session_draft(&mut self, cx: &mut Context<Self>) {
        if self
            .state
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| draft.submitting)
        {
            return;
        }
        let draft_key = current_attachment_draft_key(&self.state);
        let removed_attachments: Vec<PromptAttachment> = draft_key
            .as_ref()
            .map(|key| {
                self.state
                    .attachments
                    .items_for_key(key)
                    .iter()
                    .filter_map(|item| item.attachment.clone())
                    .collect()
            })
            .unwrap_or_default();
        self.state.cancel_new_session_draft();
        self.cancel_voice_listening_and_auto_listen(cx);
        if let Some(key) = draft_key {
            self.state.attachments.clear_key(&key);
        }
        self.cleanup_unreferenced_upload_attachments(&removed_attachments, cx);
        self.ensure_active_session_messages();
        self.sync_chat_list_reset();
        self.sync_composer_state(cx);
        self.sync_wizard_input_to_active_step(cx);
        cx.notify();
    }

    fn handle_submit_from_button(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.composer_eligibility().is_editable() {
            return;
        }
        if self.state.workflows.attach.is_some()
            && (self.wf_attach_submit_in_flight
                || self.state.workflows.action_pending
                || is_workflow_attach_disabled(&self.state))
        {
            return;
        }
        let prompt = self
            .composer
            .update(cx, |composer, cx| composer.take_trimmed_prompt(cx));
        if let Some(prompt) = prompt {
            self.submit_prompt(prompt, window, cx);
        } else {
            let items = composer_attachment_items(&self.state);
            if self.state.workflows.attach.is_some()
                || !ready_prompt_attachments(&items).is_empty()
                || self.state.active_pending_quote().is_some()
            {
                self.submit_prompt(String::new(), window, cx);
            }
        }
    }

    fn restore_composer_prompt_preserving_draft(&mut self, prompt: &str, cx: &mut Context<Self>) {
        if prompt.trim().is_empty() {
            return;
        }
        let existing = self.composer.read(cx).content().to_string();
        let restored = WorkspaceState::merge_queued_prompt_into_draft(&existing, prompt);
        self.composer.update(cx, |composer, cx| {
            composer.restore_text(restored, cx);
        });
    }

    pub(crate) fn submit_attach_run(
        &mut self,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = prompt.trim().to_string();
        if self.wf_attach_submit_in_flight || self.state.workflows.action_pending {
            self.restore_composer_prompt_preserving_draft(&prompt, cx);
            cx.notify();
            return;
        }
        self.state.close_composer_pickers();

        // Composer attachments are merged into the workflow run payload
        // (`Append` -> Step 0, `TemplateVars` -> first agent_prompt step).
        let composer_attachments =
            ready_prompt_attachments(&composer_attachment_items(&self.state));
        let mut in_flight_upload_ids: Vec<String> = composer_attachments
            .iter()
            .filter(|att| att.kind == ATTACHMENT_KIND_UPLOAD && !att.id.is_empty())
            .map(|att| att.id.clone())
            .collect();
        // Step-editor draft uploads inside the attach draft are bound by this
        // submit too — protect them until the engine call finishes.
        if let Some(attach) = self.state.workflows.attach.as_ref() {
            for step in &attach.steps {
                for att in &step.attachments {
                    if att.kind == ATTACHMENT_KIND_UPLOAD && !att.id.is_empty() {
                        in_flight_upload_ids.push(att.id.clone());
                    }
                }
            }
        }

        let input = match prepare_attach_start_run(&self.state, &prompt, &composer_attachments) {
            Ok(input) => input,
            Err(err_msg) => {
                if let Some(attach) = self.state.workflows.attach.as_mut() {
                    attach.error = Some(err_msg);
                }
                self.restore_composer_prompt_preserving_draft(&prompt, cx);
                self.sync_composer_state(cx);
                cx.notify();
                return;
            }
        };

        let Some(engine) = self.server_handle.as_ref().map(|h| h.workflow_engine()) else {
            apply_workflow_engine_availability(&mut self.state.workflows, false);
            if let Some(attach) = self.state.workflows.attach.as_mut() {
                attach.error = Some(workflow_offline_banner_text().to_string());
            }
            self.restore_composer_prompt_preserving_draft(&prompt, cx);
            self.sync_composer_state(cx);
            cx.notify();
            return;
        };

        let submitted_is_draft = self.state.new_session_draft.is_some();
        let submitted_selected_session_id = self.state.selected_session_id.clone();

        self.wf_attach_submit_in_flight = true;
        self.state.workflows.action_pending = true;
        // Keep submitted upload IDs protected from the orphan sweeper until the
        // blocking engine call binds them to the new run (or fails).
        self.state
            .workflows
            .in_flight_upload_ids
            .extend(in_flight_upload_ids.iter().cloned());
        self.sync_protected_attachment_ids();
        if let Some(attach) = self.state.workflows.attach.as_mut() {
            attach.error = None;
        }
        self.workflow_refresh_generation = self.workflow_refresh_generation.saturating_add(1);
        cx.notify();

        let now_ms = now_epoch_ms();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { execute_start_run_blocking(&engine, input, now_ms) })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                view.wf_attach_submit_in_flight = false;
                view.state.workflows.action_pending = false;
                for id in &in_flight_upload_ids {
                    view.state.workflows.in_flight_upload_ids.remove(id);
                }
                let same_attach_context = (view.state.new_session_draft.is_some()
                    == submitted_is_draft)
                    && (submitted_is_draft
                        || view.state.selected_session_id == submitted_selected_session_id);

                match result {
                    Ok((run_id, templates, runs)) => {
                        view.workflow_refresh_generation =
                            view.workflow_refresh_generation.saturating_add(1);
                        view.apply_replaced_workflows(templates, runs, cx);
                        view.state.workflows.set_attach(None);
                        // Submitted step-editor drafts are now Bound to the run;
                        // stop tracking them as created drafts.
                        view.state
                            .workflows
                            .step_attachment_ui
                            .created_draft_upload_ids
                            .retain(|id| !in_flight_upload_ids.contains(id));
                        view.state.workflows.select_run(Some(run_id.clone()));
                        view.state.open_workflows(WorkflowTab::Runs, Some(run_id));
                        if same_attach_context {
                            // Submitted chips are now bound to the run; clear them
                            // (never delete — the server owns the Bound records).
                            if let Some(key) = current_attachment_draft_key(&view.state) {
                                view.state.attachments.clear_key(&key);
                            }
                            view.composer.update(cx, |composer, cx| {
                                composer.restore_text(String::new(), cx);
                            });
                        }
                        view.sync_workflow_checkpoint_note_input(cx);
                        view.sync_composer_state(cx);
                        window.focus(&view.focus_handle);
                    }
                    Err(err) => {
                        let msg = format_workflow_error(&err);
                        if same_attach_context
                            && let Some(attach) = view.state.workflows.attach.as_mut()
                        {
                            attach.error = Some(msg);
                            view.restore_composer_prompt_preserving_draft(&prompt, cx);
                        } else {
                            view.state.workflows.action_error = Some(msg);
                        }
                        if should_refresh_workflows_on_error(&err) {
                            view.refresh_workflows_from_engine(cx);
                        }
                        view.sync_composer_state(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn submit_prompt(
        &mut self,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_prompt_with_optional_window(prompt, Some(window), cx);
    }

    pub(crate) fn submit_prompt_with_optional_window(
        &mut self,
        prompt: String,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let attachment_items = composer_attachment_items(&self.state);
        let ready_attachments = ready_prompt_attachments(&attachment_items);
        let has_error_chip = attachment_items
            .iter()
            .any(|item| item.status == ComposerAttachmentStatus::Error);
        let quote_target_key = self.state.current_quote_target_key();
        let pending_quote = self.state.take_active_pending_quote();
        let raw_prompt = prompt.trim().to_string();

        let restore_quote = |state: &mut WorkspaceState| {
            if let (Some(key), Some(q)) = (quote_target_key.as_ref(), pending_quote.as_ref()) {
                state.quote_reply.set(key.clone(), q.clone());
            }
        };

        if has_error_chip {
            self.report_attachment_error(
                "Một số tệp đính kèm tải lên thất bại. Hãy xóa các chip lỗi trước khi gửi."
                    .to_string(),
            );
            restore_quote(&mut self.state);
            self.restore_composer_prompt_preserving_draft(&raw_prompt, cx);
            self.sync_composer_state(cx);
            cx.notify();
            return;
        }

        let composed_prompt = compose_prompt_with_quote(
            pending_quote.as_ref(),
            &raw_prompt,
            detect_leading_skill_token(&raw_prompt),
        );
        let (composed_prompt, subagent_cleared) = {
            let ws_for_sub = self
                .state
                .new_session_draft
                .as_ref()
                .map(|d| d.workspace_path.as_str())
                .or_else(|| {
                    self.state
                        .active_session()
                        .map(|s| s.workspace_path.as_str())
                })
                .unwrap_or("");
            let agent_for_sub = self
                .state
                .new_session_draft
                .as_ref()
                .map(|d| d.agent_type.clone())
                .or_else(|| self.state.active_session().map(|s| s.agent_type.clone()))
                .unwrap_or(AgentType::Antigravity);
            if self.state.dismissed_subagent_mention_prompt.as_deref() == Some(raw_prompt.as_str())
            {
                (composed_prompt, true)
            } else if let Some(m) = self.state.extensions.resolve_composer_subagent_mention(
                &raw_prompt,
                ws_for_sub,
                &agent_for_sub,
            ) {
                let body = if m.body.is_empty() {
                    composed_prompt
                } else {
                    m.body
                };
                (
                    agent_desk_core::branch::prepend_hidden_context(&m.hidden_context, &body),
                    true,
                )
            } else {
                (composed_prompt, false)
            }
        };
        if subagent_cleared {
            self.state.dismissed_subagent_mention_prompt = None;
        }
        self.state.skill_model_hint = None;

        // Stage 2E-2: composer attachments compose into the attached workflow
        // run (Step 0 for `Append`, first agent_prompt step for `TemplateVars`).
        if self.state.workflows.attach.is_some() {
            if let Some(window) = window {
                self.submit_attach_run(composed_prompt, window, cx);
            } else {
                restore_quote(&mut self.state);
                self.restore_composer_prompt_preserving_draft(&raw_prompt, cx);
                self.sync_composer_state(cx);
                cx.notify();
            }
            return;
        }
        if raw_prompt.is_empty() && ready_attachments.is_empty() && pending_quote.is_none() {
            return;
        }
        let prompt = composed_prompt;
        self.state.close_composer_pickers();

        if let Some(draft) = self.state.new_session_draft.clone() {
            if draft.submitting {
                restore_quote(&mut self.state);
                self.sync_composer_state(cx);
                return;
            }
            if !self.state.is_agent_enabled(&draft.agent_type) {
                self.state.load_error = Some(format!(
                    "{} đang bị tắt trong Settings — bật lại hoặc chọn agent khác để tạo phiên.",
                    draft.agent_type.display_name()
                ));
                restore_quote(&mut self.state);
                self.restore_composer_prompt_preserving_draft(&raw_prompt, cx);
                self.sync_composer_state(cx);
                cx.notify();
                return;
            }
            if !agent_supports_images(&draft.agent_type)
                && ready_attachments.iter().any(|item| item.is_image)
            {
                self.report_attachment_error(
                    "Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh.".to_string(),
                );
                restore_quote(&mut self.state);
                self.restore_composer_prompt_preserving_draft(&raw_prompt, cx);
                self.sync_composer_state(cx);
                cx.notify();
                return;
            }
            let model = if agent_model_locked(&draft.agent_type) {
                None
            } else {
                self.state.effective_model_for_active()
            };

            if !ready_attachments.is_empty() {
                self.submit_draft_prompt_with_attachments(
                    prompt,
                    draft,
                    model,
                    ready_attachments,
                    cx,
                );
                return;
            }

            self.dispatch_new_session_draft(prompt, draft, model, Vec::new(), cx);
            return;
        }

        let eligibility = self.state.composer_eligibility();
        if eligibility == ComposerEligibility::QueueWhileBusy {
            let Some(sess) = self.state.active_session().cloned() else {
                restore_quote(&mut self.state);
                self.composer.update(cx, |composer, cx| {
                    composer.restore_text(raw_prompt, cx);
                });
                self.sync_composer_state(cx);
                cx.notify();
                return;
            };
            let model = self.state.effective_model_for_active();
            if ready_attachments.is_empty() {
                self.state.enqueue_prompt(&sess.id, prompt, model);
            } else {
                self.state.enqueue_prompt_with_attachments(
                    &sess.id,
                    prompt,
                    model,
                    ready_attachments.clone(),
                );
                if let Some(key) = current_attachment_draft_key(&self.state) {
                    self.state.attachments.clear_key(&key);
                }
            }
            self.sync_composer_state(cx);
            self.sync_protected_attachment_ids();
            self.sync_queued_sessions_to_server();
            cx.notify();
            return;
        }

        if eligibility != ComposerEligibility::Enabled {
            restore_quote(&mut self.state);
            self.composer.update(cx, |composer, cx| {
                composer.restore_text(raw_prompt, cx);
            });
            self.sync_composer_state(cx);
            cx.notify();
            return;
        }

        let Some(sess) = self.state.active_session().cloned() else {
            restore_quote(&mut self.state);
            self.composer.update(cx, |composer, cx| {
                composer.restore_text(raw_prompt, cx);
            });
            self.sync_composer_state(cx);
            cx.notify();
            return;
        };

        let model = capture_session_prompt_model(&self.state, &sess.id);

        if let Some(handle) = self.server_handle.clone() {
            if !self.wf_prompt_guard_in_flight.insert(sess.id.clone()) {
                restore_quote(&mut self.state);
                self.composer.update(cx, |composer, cx| {
                    composer.restore_text(raw_prompt, cx);
                });
                self.sync_composer_state(cx);
                cx.notify();
                return;
            }
            let engine = handle.workflow_engine();
            let sid = sess.id.clone();
            let sid_bg = sid.clone();
            let attachments_for_guard = ready_attachments.clone();
            let quote_key_for_guard = quote_target_key.clone();
            let pending_quote_for_guard = pending_quote.clone();
            let raw_prompt_for_guard = raw_prompt.clone();
            cx.spawn(async move |this, cx| {
                let locked = cx
                    .background_executor()
                    .spawn(async move { engine.is_session_locked_by_running_step(&sid_bg) })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.wf_prompt_guard_in_flight.remove(&sid);
                    if locked || view.state.is_session_locked_by_workflow(&sid) {
                        let msg = format_metadata_error(&MetadataError::Conflict {
                            code: "session_locked_by_workflow",
                            message: "Session is locked by active workflow step".to_string(),
                        });
                        if find_session_workspace_path(&view.state, &sid).is_some() {
                            view.state.session_errors.insert(sid, msg);
                        } else {
                            view.state.metadata_error = Some(msg);
                        }
                        if let (Some(key), Some(q)) = (
                            quote_key_for_guard.as_ref(),
                            pending_quote_for_guard.as_ref(),
                        ) {
                            view.state.quote_reply.set(key.clone(), q.clone());
                        }
                        let existing = view.composer.read(cx).content().to_string();
                        let restored = WorkspaceState::merge_queued_prompt_into_draft(
                            &existing,
                            &raw_prompt_for_guard,
                        );
                        view.composer.update(cx, |composer, cx| {
                            composer.restore_text(restored, cx);
                        });
                        view.refresh_workflows_from_engine(cx);
                        view.sync_inbox_list(false);
                        view.sync_composer_state(cx);
                        cx.notify();
                        return;
                    }
                    if resolve_manual_prompt_dispatch_target(&view.state, &sid, model.clone())
                        .is_none()
                    {
                        view.dispatch_manual_prompt_to_acp(
                            sid,
                            prompt,
                            model,
                            attachments_for_guard.clone(),
                            cx,
                        );
                        return;
                    }
                    if view.state.is_local_turn_active(&sid) {
                        if attachments_for_guard.is_empty() {
                            view.state.enqueue_prompt(&sid, prompt, model);
                        } else {
                            view.state.enqueue_prompt_with_attachments(
                                &sid,
                                prompt,
                                model,
                                attachments_for_guard.clone(),
                            );
                            if let Some(key) = current_attachment_draft_key(&view.state) {
                                view.state.attachments.clear_key(&key);
                            }
                            view.sync_protected_attachment_ids();
                        }
                        view.sync_composer_state(cx);
                        view.sync_queued_sessions_to_server();
                        cx.notify();
                        return;
                    }
                    view.dispatch_manual_prompt_to_acp(
                        sid,
                        prompt,
                        model,
                        attachments_for_guard,
                        cx,
                    );
                });
            })
            .detach();
            return;
        }

        self.sync_composer_state(cx);
        self.dispatch_manual_prompt_to_acp(sess.id, prompt, model, ready_attachments, cx);
    }

    /// Resolves composer attachments on the background pool, then dispatches
    /// the new-session draft (New/Sub/Branch) with verified attachments.
    fn submit_draft_prompt_with_attachments(
        &mut self,
        prompt: String,
        draft: NewSessionDraft,
        model: Option<String>,
        attachments: Vec<PromptAttachment>,
        cx: &mut Context<Self>,
    ) {
        if draft.submitting {
            return;
        }
        let Some(store) = self.settings_store.clone() else {
            self.state.load_error =
                Some("Không thể mở cơ sở dữ liệu state.db để đính kèm tệp.".to_string());
            self.restore_composer_prompt_preserving_draft(&prompt, cx);
            self.sync_composer_state(cx);
            cx.notify();
            return;
        };
        let hub_db = self.paths.hub_db.clone();
        let workspace_path = draft.workspace_path.clone();
        self.begin_draft_submission(prompt.clone(), attachments.clone(), now_epoch_ms());
        self.sync_composer_state(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let store = Arc::clone(&store);
                    let hub_db = hub_db.clone();
                    let workspace_path = workspace_path.clone();
                    let attachments = attachments.clone();
                    async move {
                        resolve_prompt_attachments(
                            Some(&store),
                            Some(&hub_db),
                            Some(&workspace_path),
                            &attachments,
                            None,
                            None,
                            None,
                            None,
                        )
                        .map_err(|err| (is_permanent_attachment_error(&err), err.to_string()))
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| match result {
                Ok(resolved) => {
                    view.dispatch_new_session_draft(prompt, draft, model, resolved, cx);
                }
                Err((_permanent, err_msg)) => {
                    view.state.clear_draft_submitting();
                    view.state.load_error = Some(err_msg);
                    view.restore_composer_prompt_preserving_draft(&prompt, cx);
                    view.sync_composer_state(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Dispatches a new-session draft (New / Sub-session / Branch) to ACP.
    /// `resolved_attachments` are pre-verified [`ResolvedPromptAttachment`]s
    /// (empty for text-only prompts).
    fn dispatch_new_session_draft(
        &mut self,
        prompt: String,
        draft: NewSessionDraft,
        model: Option<String>,
        resolved_attachments: Vec<ResolvedPromptAttachment>,
        cx: &mut Context<Self>,
    ) {
        if draft.submitting {
            return;
        }
        if !agent_supports_images(&draft.agent_type)
            && resolved_attachments
                .iter()
                .any(|item| item.attachment.is_image)
        {
            self.state.clear_draft_submitting();
            self.state.load_error =
                Some("Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh.".to_string());
            self.restore_composer_prompt_preserving_draft(&prompt, cx);
            self.sync_composer_state(cx);
            cx.notify();
            return;
        }

        let pending_attachments: Vec<PromptAttachment> = resolved_attachments
            .iter()
            .map(|item| item.attachment.clone())
            .collect();

        if let Some(branch_source) = draft.branch_source.clone() {
            let Some(store) = self.settings_store.clone() else {
                self.state.clear_draft_submitting();
                self.state.load_error =
                    Some("Không thể mở cơ sở dữ liệu state.db để lưu nhánh hội thoại.".to_string());
                self.composer.update(cx, |composer, cx| {
                    composer.restore_text(prompt, cx);
                });
                self.sync_composer_state(cx);
                cx.notify();
                return;
            };
            let Some(source_sess) = self
                .state
                .snapshot
                .sessions
                .iter()
                .chain(self.state.synthetic_sessions.values())
                .find(|sess| sess.id == branch_source.session_id)
                .cloned()
            else {
                self.state.clear_draft_submitting();
                self.state.load_error = Some("Không tìm thấy phiên nguồn để rẽ nhánh.".to_string());
                self.composer.update(cx, |composer, cx| {
                    composer.restore_text(prompt, cx);
                });
                self.sync_composer_state(cx);
                cx.notify();
                return;
            };
            let effective_parent_id =
                resolve_root_session_id(&self.state.snapshot.sessions, &branch_source.session_id)
                    .or(draft.parent_session_id.clone())
                    .unwrap_or_else(|| branch_source.session_id.clone());

            self.begin_draft_submission(prompt.clone(), pending_attachments, now_epoch_ms());
            self.sync_composer_state(cx);
            cx.notify();

            let paths = self.paths.clone();
            let acp = Arc::clone(&self.acp);
            let server_handle = self.server_handle.clone();
            let workspace_path = draft.workspace_path;
            let prompt_for_bg = prompt.clone();
            let resolved_for_bg = resolved_attachments.clone();

            cx.spawn(async move |this, cx| {
                let result: Result<(), String> = cx
                    .background_executor()
                    .spawn(async move {
                        let source_msgs = load_session_messages_with_store(
                            &paths,
                            &source_sess,
                            Some(&store),
                        )
                        .map_err(|err| format!("Không thể tải lịch sử phiên nguồn: {err}"))?;
                        let snapshot_msgs =
                            filter_messages_up_to_step(&source_msgs, branch_source.step_index);
                        if snapshot_msgs.is_empty() {
                            return Err(format_metadata_error(&MetadataError::InvalidInput {
                                code: "empty_branch_snapshot",
                                message: "No source messages found up to step".to_string(),
                            }));
                        }
                        let handoff_input: &str = if prompt_for_bg.trim().is_empty() {
                            EMPTY_ATTACHMENT_PROMPT_FALLBACK
                        } else {
                            prompt_for_bg.as_str()
                        };
                        let (dispatched_prompt, has_handoff) = build_branch_handoff_prompt(
                            AgentType::Antigravity,
                            &snapshot_msgs,
                            handoff_input,
                        );
                        // ACP text the agent actually receives — recorded for
                        // transcript rehydration matching.
                        let acp_dispatched_text =
                            build_acp_prompt_text(&dispatched_prompt, &resolved_for_bg);
                        let created_at_ms = now_epoch_ms();
                        let origin = SessionBranchOrigin {
                            source_session_id: branch_source.session_id,
                            source_session_title: branch_source.session_title,
                            source_step_index: branch_source.step_index,
                            snapshot_count: snapshot_msgs.len(),
                            created_at_ms,
                        };
                        let store_cb = Arc::clone(&store);
                        let server_cb = server_handle.clone();
                        let base_on_created: SessionCreatedCallback =
                            Box::new(move |new_sid| {
                                if let Err(err) = save_session_branch_and_parent(
                                    &store_cb,
                                    new_sid,
                                    &effective_parent_id,
                                    origin,
                                    &snapshot_msgs,
                                    now_epoch_ms(),
                                ) {
                                    eprintln!(
                                        "[agent-desk] warning: failed to save branch metadata for session {new_sid}: {err}"
                                    );
                                }
                                if let Some(handle) = server_cb {
                                    handle.broadcast_resync();
                                }
                            });
                        let clean_prompt = prompt_for_bg.clone();
                        let on_created = with_attachment_session_binding(
                            Some(base_on_created),
                            Some(Arc::clone(&store)),
                            resolved_for_bg.clone(),
                            clean_prompt,
                            acp_dispatched_text,
                            server_handle.clone(),
                        );
                        let protected_ids = protect_upload_ids_for_create(
                            server_handle.as_deref(),
                            &resolved_for_bg,
                        );
                        let (on_created, on_create_failed) =
                            if protected_ids.is_empty() {
                                (on_created, None)
                            } else {
                                let unprotect_handle = server_handle.clone();
                                let unprotect_ids = protected_ids.clone();
                                let inner = on_created;
                                let wrapped: SessionCreatedCallback =
                                    Box::new(move |new_sid| {
                                        if let Some(cb) = inner {
                                            cb(new_sid);
                                        }
                                        unprotect_upload_ids_for_create(
                                            unprotect_handle.as_deref(),
                                            &unprotect_ids,
                                        );
                                    });
                                let fail_handle = server_handle.clone();
                                let fail_ids = protected_ids.clone();
                                let failed =
                                    Box::new(move |_err: String| {
                                        unprotect_upload_ids_for_create(
                                            fail_handle.as_deref(),
                                            &fail_ids,
                                        );
                                    })
                                        as SessionCreateFailedCallback;
                                (Some(wrapped), Some(failed))
                            };
                        let start_result = acp.start_session_with_options(
                            workspace_path,
                            prompt_for_bg,
                            StartSessionOptions {
                                model,
                                dispatched_prompt: has_handoff.then_some(dispatched_prompt),
                                attachments: resolved_for_bg,
                                on_created,
                                on_create_failed,
                                suppress_create_failed_event: false,
                            },
                        );
                        if start_result.is_err() {
                            unprotect_upload_ids_for_create(
                                server_handle.as_deref(),
                                &protected_ids,
                            );
                        }
                        start_result.map_err(|err| err.to_string())
                    })
                    .await;

                if let Err(err_msg) = result {
                    let _ = this.update(cx, |view, cx| {
                        view.state.clear_draft_submitting();
                        view.state.load_error = Some(err_msg);
                        view.composer.update(cx, |composer, cx| {
                            composer.restore_text(prompt, cx);
                        });
                        view.sync_composer_state(cx);
                        cx.notify();
                    });
                }
            })
            .detach();
            return;
        }

        let clean_parent_id = draft
            .parent_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let clean_group_id = draft
            .group_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let on_created = if let Some(parent_id) = clean_parent_id {
            let Some(store) = self.settings_store.clone() else {
                self.state.clear_draft_submitting();
                self.state.load_error =
                    Some("Không thể mở cơ sở dữ liệu state.db để liên kết phiên con.".to_string());
                self.composer.update(cx, |composer, cx| {
                    composer.restore_text(prompt, cx);
                });
                self.sync_composer_state(cx);
                cx.notify();
                return;
            };
            let Some(effective_parent_id) =
                resolve_root_session_id(&self.state.snapshot.sessions, &parent_id)
            else {
                self.state.clear_draft_submitting();
                self.state.metadata_error = Some(
                    "Không tìm thấy phiên cha để tạo phiên con (có thể đã bị xóa).".to_string(),
                );
                self.composer.update(cx, |composer, cx| {
                    composer.restore_text(prompt, cx);
                });
                self.sync_composer_state(cx);
                cx.notify();
                return;
            };
            let server_cb = self.server_handle.clone();
            Some(Box::new(move |new_sid: &str| {
                if let Err(err) = link_new_session_parent_raw(
                    &store,
                    new_sid,
                    &effective_parent_id,
                    now_epoch_ms(),
                ) {
                    eprintln!(
                        "[agent-desk] warning: failed to link parent for new session {new_sid}: {err}"
                    );
                }
                if let Some(handle) = server_cb {
                    handle.broadcast_resync();
                }
            }) as SessionCreatedCallback)
        } else if let Some(group_id) = clean_group_id {
            let Some(store) = self.settings_store.clone() else {
                self.state.clear_draft_submitting();
                self.state.load_error = Some(
                    "Không thể mở cơ sở dữ liệu state.db để gán nhóm cho phiên mới.".to_string(),
                );
                self.composer.update(cx, |composer, cx| {
                    composer.restore_text(prompt, cx);
                });
                self.sync_composer_state(cx);
                cx.notify();
                return;
            };
            let server_cb = self.server_handle.clone();
            Some(Box::new(move |new_sid: &str| {
                if let Err(err) =
                    link_new_session_group_raw(&store, new_sid, &group_id, now_epoch_ms())
                {
                    eprintln!(
                        "[agent-desk] warning: failed to link group for new session {new_sid}: {err}"
                    );
                }
                if let Some(handle) = server_cb {
                    handle.broadcast_resync();
                }
            }) as SessionCreatedCallback)
        } else {
            None
        };

        let acp_dispatched_text = build_acp_prompt_text(&prompt, &resolved_attachments);
        let on_created = with_attachment_session_binding(
            on_created,
            self.settings_store.clone(),
            resolved_attachments.clone(),
            prompt.clone(),
            acp_dispatched_text,
            self.server_handle.clone(),
        );
        let protected_ids =
            protect_upload_ids_for_create(self.server_handle.as_deref(), &resolved_attachments);
        let (on_created, on_create_failed) = if protected_ids.is_empty() {
            (on_created, None)
        } else {
            let unprotect_handle = self.server_handle.clone();
            let unprotect_ids = protected_ids.clone();
            let inner = on_created;
            let wrapped: SessionCreatedCallback = Box::new(move |new_sid| {
                if let Some(cb) = inner {
                    cb(new_sid);
                }
                unprotect_upload_ids_for_create(unprotect_handle.as_deref(), &unprotect_ids);
            });
            let fail_handle = self.server_handle.clone();
            let fail_ids = protected_ids.clone();
            let failed = Box::new(move |_err: String| {
                unprotect_upload_ids_for_create(fail_handle.as_deref(), &fail_ids);
            }) as SessionCreateFailedCallback;
            (Some(wrapped), Some(failed))
        };

        self.begin_draft_submission(prompt.clone(), pending_attachments, now_epoch_ms());
        self.sync_composer_state(cx);
        let start_agent = draft.agent_type.clone();
        let start_model = if agent_model_locked(&start_agent) {
            None
        } else {
            model
        };
        let start_result = self.acp.start_session_for_agent(
            start_agent,
            draft.workspace_path,
            prompt.clone(),
            StartSessionOptions {
                model: start_model,
                dispatched_prompt: None,
                attachments: resolved_attachments,
                on_created,
                on_create_failed,
                suppress_create_failed_event: false,
            },
        );
        if start_result.is_err() {
            unprotect_upload_ids_for_create(self.server_handle.as_deref(), &protected_ids);
        }
        if let Err(err) = start_result {
            self.state.clear_draft_submitting();
            self.state.load_error = Some(err.to_string());
            self.composer.update(cx, |composer, cx| {
                composer.restore_text(prompt, cx);
            });
            self.sync_composer_state(cx);
        }
        cx.notify();
    }

    fn dispatch_manual_prompt_to_acp(
        &mut self,
        session_id: String,
        prompt: String,
        model: Option<String>,
        attachments: Vec<PromptAttachment>,
        cx: &mut Context<Self>,
    ) {
        let Some((workspace_path, dispatch_model)) =
            resolve_manual_prompt_dispatch_target(&self.state, &session_id, model)
        else {
            self.state.metadata_error = Some(
                "Không thể gửi tin nhắn: phiên làm việc không còn tồn tại hoặc thiếu đường dẫn workspace."
                    .to_string(),
            );
            let existing = self.composer.read(cx).content().to_string();
            let restored = WorkspaceState::merge_queued_prompt_into_draft(&existing, &prompt);
            self.composer.update(cx, |composer, cx| {
                composer.restore_text(restored, cx);
            });
            self.sync_inbox_list(false);
            self.sync_composer_state(cx);
            cx.notify();
            return;
        };

        if self.state.chat_view_mode == ChatViewMode::Diff {
            self.state.set_chat_view_mode(ChatViewMode::Chat);
            self.sync_chat_list_reset();
            cx.notify();
        }

        let target_agent = self.state.active_composer_agent_type();
        if !agent_supports_images(&target_agent) && attachments.iter().any(|item| item.is_image) {
            self.state.session_errors.insert(
                session_id,
                "Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh.".to_string(),
            );
            let existing = self.composer.read(cx).content().to_string();
            let restored = WorkspaceState::merge_queued_prompt_into_draft(&existing, &prompt);
            self.composer.update(cx, |composer, cx| {
                composer.restore_text(restored, cx);
            });
            self.sync_inbox_list(false);
            self.sync_composer_state(cx);
            cx.notify();
            return;
        }

        if !attachments.is_empty() {
            self.dispatch_manual_prompt_with_attachments(
                session_id,
                workspace_path,
                prompt,
                dispatch_model,
                attachments,
                cx,
            );
            return;
        }

        let dispatch_model = if agent_model_locked(&target_agent) {
            None
        } else {
            dispatch_model
        };
        let Some(session_obj) = self
            .state
            .snapshot
            .sessions
            .iter()
            .chain(self.state.synthetic_sessions.values())
            .find(|sess| sess.id == session_id)
            .cloned()
        else {
            self.state
                .session_errors
                .insert(session_id, "Không tìm thấy phiên làm việc.".to_string());
            self.restore_composer_prompt_preserving_draft(&prompt, cx);
            cx.notify();
            return;
        };
        if !self.state.is_agent_enabled(&target_agent) {
            self.state.session_errors.insert(
                session_id,
                format!(
                    "{} đang bị tắt trong Settings — bật lại hoặc chọn agent khác để tiếp tục.",
                    target_agent.display_name()
                ),
            );
            self.restore_composer_prompt_preserving_draft(&prompt, cx);
            cx.notify();
            return;
        }
        let acp = Arc::clone(&self.acp);
        let paths = self.paths.clone();
        let store = self.settings_store.clone();
        let now_ms = now_epoch_ms();
        let sid_bg = session_id.clone();
        let prompt_bg = prompt.clone();
        let explicit_bg = if agent_model_locked(&target_agent) {
            None
        } else {
            self.state.explicit_model_for_active().or(dispatch_model)
        };
        let settings_default_bg = self
            .state
            .coding_agent_settings
            .default_model_for(&target_agent)
            .map(str::to_string);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    dispatch_session_prompt(
                        &acp,
                        &paths,
                        store.as_ref(),
                        HandoffDispatchRequest {
                            session: session_obj,
                            target_agent,
                            prompt: prompt_bg,
                            model: explicit_bg,
                            settings_default_model: settings_default_bg,
                            attachments: Vec::new(),
                            now_ms,
                            on_peer_create_failed: None,
                        },
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(outcome) => {
                    view.state.session_errors.remove(&sid_bg);
                    if outcome.is_multi_agent {
                        if let Some(handle) = &view.server_handle {
                            handle.broadcast_resync();
                        }
                        view.reload(cx);
                    }
                    view.sync_inbox_list(false);
                    view.sync_composer_state(cx);
                    cx.notify();
                }
                Err(err) => {
                    view.state.session_errors.insert(sid_bg, err.to_string());
                    view.restore_composer_prompt_preserving_draft(&prompt, cx);
                    view.sync_inbox_list(false);
                    view.sync_composer_state(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Attachment-carrying variant of [`Self::dispatch_manual_prompt_to_acp`]:
    /// resolves uploads/workspace files on the background pool, records the
    /// message->attachment binding before dispatch, and rolls it back on
    /// failure. Mirrors the server route in `routes.rs::send_session_prompt`.
    fn dispatch_manual_prompt_with_attachments(
        &mut self,
        session_id: String,
        workspace_path: String,
        prompt: String,
        dispatch_model: Option<String>,
        attachments: Vec<PromptAttachment>,
        cx: &mut Context<Self>,
    ) {
        if !self
            .state
            .dispatching_manual_sessions
            .insert(session_id.clone())
        {
            return;
        }
        let Some(store) = self.settings_store.clone() else {
            self.state.dispatching_manual_sessions.remove(&session_id);
            self.state.session_errors.insert(
                session_id,
                "Kho lưu trữ đính kèm không khả dụng.".to_string(),
            );
            self.restore_composer_prompt_preserving_draft(&prompt, cx);
            self.sync_composer_state(cx);
            cx.notify();
            return;
        };
        let hub_db = self.paths.hub_db.clone();
        let paths = self.paths.clone();
        let session_for_load = self
            .state
            .snapshot
            .sessions
            .iter()
            .chain(self.state.synthetic_sessions.values())
            .find(|sess| sess.id == session_id)
            .cloned();
        let draft_key = AttachmentUiState::draft_key_for_context(&ComposerDraftContext::Session {
            session_id: &session_id,
        });
        // Consume composer chips synchronously before awaiting so a second Enter
        // cannot re-submit or enqueue the same attachments while resolution runs.
        let taken_chips = self.state.attachments.take_key(&draft_key);
        let in_flight_ids: Vec<String> = attachments
            .iter()
            .filter(|att| att.kind == ATTACHMENT_KIND_UPLOAD && !att.id.is_empty())
            .map(|att| att.id.clone())
            .collect();
        for id in &in_flight_ids {
            self.state.in_flight_manual_upload_ids.insert(id.clone());
        }
        self.sync_composer_state(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let prepared = cx
                .background_executor()
                .spawn({
                    let store = Arc::clone(&store);
                    let hub_db = hub_db.clone();
                    let workspace_path = workspace_path.clone();
                    let attachments = attachments.clone();
                    let session_for_load = session_for_load.clone();
                    let paths = paths.clone();
                    let session_id_bg = session_id.clone();
                    let prompt_bg = prompt.clone();
                    async move {
                        let resolved = resolve_prompt_attachments(
                            Some(&store),
                            Some(&hub_db),
                            Some(&workspace_path),
                            &attachments,
                            None,
                            None,
                            Some(&session_id_bg),
                            None,
                        )
                        .map_err(|err| (is_permanent_attachment_error(&err), err.to_string()))?;
                        let baseline = match session_for_load.as_ref() {
                            Some(sess) => {
                                load_session_messages_with_store(&paths, sess, Some(store.as_ref()))
                                    .map(|msgs| {
                                        msgs.iter()
                                            .filter(|m| m.role == "user" && !m.is_branch_context)
                                            .count()
                                    })
                                    .unwrap_or(0)
                            }
                            None => 0,
                        };
                        let dispatched_content = build_acp_prompt_text(&prompt_bg, &resolved);
                        let binding = MessageAttachmentBinding {
                            session_id: session_id_bg.clone(),
                            clean_content: prompt_bg.clone(),
                            dispatched_content,
                            baseline_user_count: baseline,
                            attachments: resolved
                                .iter()
                                .map(|item| item.attachment.clone())
                                .collect(),
                            created_at_ms: now_epoch_ms(),
                            ..Default::default()
                        };
                        let binding_id = record_message_attachment_binding(&store, binding)
                            .map_err(|err| {
                                (is_permanent_attachment_error(&err), err.to_string())
                            })?;
                        Ok::<_, (bool, String)>((resolved, binding_id))
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let (resolved, binding_id) = match prepared {
                    Ok(pair) => pair,
                    Err((_permanent, err_msg)) => {
                        view.state.dispatching_manual_sessions.remove(&session_id);
                        view.state
                            .attachments
                            .restore_items_preserving_existing(&draft_key, taken_chips);
                        for id in &in_flight_ids {
                            view.state.in_flight_manual_upload_ids.remove(id);
                        }
                        view.restore_composer_prompt_preserving_draft(&prompt, cx);
                        view.state.session_errors.insert(session_id, err_msg);
                        view.sync_inbox_list(false);
                        view.sync_composer_state(cx);
                        cx.notify();
                        return;
                    }
                };
                let send_agent = view.state.active_composer_agent_type();
                let Some(session_obj) = session_for_load.clone() else {
                    view.state.dispatching_manual_sessions.remove(&session_id);
                    view.state
                        .attachments
                        .restore_items_preserving_existing(&draft_key, taken_chips);
                    for id in &in_flight_ids {
                        view.state.in_flight_manual_upload_ids.remove(id);
                    }
                    view.restore_composer_prompt_preserving_draft(&prompt, cx);
                    view.state
                        .session_errors
                        .insert(session_id, "Không tìm thấy phiên làm việc.".to_string());
                    view.sync_inbox_list(false);
                    view.sync_composer_state(cx);
                    cx.notify();
                    return;
                };
                let acp = Arc::clone(&view.acp);
                let paths = view.paths.clone();
                let store_opt = view.settings_store.clone();
                let rollback_store = store_opt.clone();
                let rollback_sid = session_id.clone();
                let rollback_bid = binding_id.clone();
                let on_peer_create_failed = if !rollback_bid.is_empty() {
                    rollback_store.map(|store_cb| {
                        Box::new(move |_err: String| {
                            let _ = remove_message_attachment_binding(
                                &store_cb,
                                &rollback_sid,
                                &rollback_bid,
                            );
                        }) as Box<dyn FnOnce(String) + Send>
                    })
                } else {
                    None
                };
                let prompt_bg = prompt.clone();
                let resolved_bg = resolved.clone();
                let now_ms = now_epoch_ms();
                let draft_key_bg = draft_key.clone();
                let sid_done = session_id.clone();
                let bid_done = binding_id.clone();
                cx.spawn(async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            dispatch_session_prompt(
                                &acp,
                                &paths,
                                store_opt.as_ref(),
                                HandoffDispatchRequest {
                                    session: session_obj,
                                    target_agent: send_agent,
                                    prompt: prompt_bg,
                                    model: dispatch_model,
                                    settings_default_model: None,
                                    attachments: resolved_bg,
                                    now_ms,
                                    on_peer_create_failed,
                                },
                            )
                        })
                        .await;
                    let _ = this.update(cx, |view, cx| match res {
                        Ok(outcome) => {
                            view.state.dispatching_manual_sessions.remove(&sid_done);
                            view.state.session_errors.remove(&sid_done);
                            let store_for_bind = view.settings_store.clone();
                            let sid_for_bind = sid_done.clone();
                            let protected_for_bind = protect_upload_ids_for_create(
                                view.server_handle.as_deref(),
                                &resolved,
                            );
                            for id in &in_flight_ids {
                                view.state.in_flight_manual_upload_ids.remove(id);
                            }
                            let upload_ids: Vec<String> = resolved
                                .iter()
                                .filter(|item| item.attachment.kind == ATTACHMENT_KIND_UPLOAD)
                                .map(|item| item.attachment.id.clone())
                                .collect();
                            if !upload_ids.is_empty()
                                && let Some(store) = store_for_bind
                            {
                                let handle_for_bind = view.server_handle.clone();
                                cx.background_executor()
                                    .spawn(async move {
                                        let _ = bind_attachments_to_session(
                                            &store,
                                            &sid_for_bind,
                                            &upload_ids,
                                        );
                                        unprotect_upload_ids_for_create(
                                            handle_for_bind.as_deref(),
                                            &protected_for_bind,
                                        );
                                    })
                                    .detach();
                            } else {
                                unprotect_upload_ids_for_create(
                                    view.server_handle.as_deref(),
                                    &protected_for_bind,
                                );
                            }
                            if outcome.is_multi_agent {
                                if let Some(handle) = &view.server_handle {
                                    handle.broadcast_resync();
                                }
                                view.reload(cx);
                            }
                            view.sync_inbox_list(false);
                            view.sync_composer_state(cx);
                            cx.notify();
                        }
                        Err(err) => {
                            view.state.dispatching_manual_sessions.remove(&sid_done);
                            view.state
                                .attachments
                                .restore_items_preserving_existing(&draft_key_bg, taken_chips);
                            for id in &in_flight_ids {
                                view.state.in_flight_manual_upload_ids.remove(id);
                            }
                            if !bid_done.is_empty()
                                && let Some(store) = view.settings_store.clone()
                            {
                                let sid_rb = sid_done.clone();
                                let bid_rb = bid_done.clone();
                                cx.background_executor()
                                    .spawn(async move {
                                        let _ = remove_message_attachment_binding(
                                            &store, &sid_rb, &bid_rb,
                                        );
                                    })
                                    .detach();
                            }
                            view.state
                                .session_errors
                                .insert(sid_done, format!("Không thể gửi tin nhắn: {err}"));
                            view.restore_composer_prompt_preserving_draft(&prompt, cx);
                            view.sync_inbox_list(false);
                            view.sync_composer_state(cx);
                            cx.notify();
                        }
                    });
                })
                .detach();
            });
        })
        .detach();
    }

    fn dispatch_queued_prompt_to_acp(
        &mut self,
        session_id: String,
        queued: QueuedPrompt,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> bool {
        if !queued.attachments.is_empty() {
            if self.state.dispatching_queued_sessions.contains(&session_id) {
                self.state.requeue_prompt_front(&session_id, queued);
                self.sync_queued_sessions_to_server();
                return false;
            }
            self.dispatch_queued_prompt_with_attachments(session_id, queued, now_ms, cx);
            return false;
        }
        let Some(workspace_path) = find_session_workspace_path(&self.state, &session_id) else {
            self.state.requeue_prompt_front(&session_id, queued);
            self.sync_queued_sessions_to_server();
            self.state.session_errors.insert(
                session_id,
                "Không thể gửi tin nhắn chờ: không có đường dẫn workspace hợp lệ.".to_string(),
            );
            self.sync_inbox_list(false);
            cx.notify();
            return false;
        };

        self.state.close_composer_pickers();
        let queued_agent = queued
            .agent_type
            .clone()
            .unwrap_or_else(|| self.state.session_agent_type(&session_id));
        let queued_model = if agent_model_locked(&queued_agent) {
            None
        } else {
            queued.model.clone()
        };
        let Some(session_obj) = self
            .state
            .snapshot
            .sessions
            .iter()
            .chain(self.state.synthetic_sessions.values())
            .find(|sess| sess.id == session_id)
            .cloned()
        else {
            self.state.requeue_prompt_front(&session_id, queued);
            self.sync_queued_sessions_to_server();
            self.state
                .session_errors
                .insert(session_id, "Không tìm thấy phiên làm việc.".to_string());
            self.sync_inbox_list(false);
            cx.notify();
            return false;
        };
        let _ = workspace_path;
        let acp = Arc::clone(&self.acp);
        let paths = self.paths.clone();
        let store = self.settings_store.clone();
        let sid_bg = session_id.clone();
        let prompt_bg = queued.prompt.clone();
        let queued_on_err = queued;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    dispatch_session_prompt(
                        &acp,
                        &paths,
                        store.as_ref(),
                        HandoffDispatchRequest {
                            session: session_obj,
                            target_agent: queued_agent,
                            prompt: prompt_bg,
                            model: queued_model,
                            settings_default_model: None,
                            attachments: Vec::new(),
                            now_ms,
                            on_peer_create_failed: None,
                        },
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(outcome) => {
                    view.state.session_errors.remove(&sid_bg);
                    let baseline_user_count = view
                        .state
                        .messages_by_session
                        .get(&sid_bg)
                        .map(|msgs| crate::state::count_non_branch_user_messages(msgs));
                    view.state
                        .streaming_turns
                        .entry(sid_bg.clone())
                        .or_insert_with(|| StreamingTurn {
                            user_prompt: queued_on_err.prompt,
                            started_at_ms: now_ms,
                            baseline_user_count,
                            ..StreamingTurn::default()
                        });
                    if view.state.new_session_draft.is_none()
                        && view.state.selected_session_id.as_deref() == Some(sid_bg.as_str())
                    {
                        if view.state.chat_view_mode == ChatViewMode::Diff {
                            view.state.set_chat_view_mode(ChatViewMode::Chat);
                        }
                        view.sync_chat_list_reset();
                    }
                    if outcome.is_multi_agent {
                        if let Some(handle) = &view.server_handle {
                            handle.broadcast_resync();
                        }
                        view.reload(cx);
                    }
                    view.sync_inbox_list(false);
                    view.sync_composer_state(cx);
                    view.sync_queued_sessions_to_server();
                    cx.notify();
                }
                Err(err) => {
                    view.state.requeue_prompt_front(&sid_bg, queued_on_err);
                    view.sync_queued_sessions_to_server();
                    view.state
                        .session_errors
                        .insert(sid_bg, format!("Không thể gửi tin nhắn chờ: {err}"));
                    view.sync_inbox_list(false);
                    cx.notify();
                }
            });
        })
        .detach();
        false
    }

    /// Attachment-carrying queued dispatch: resolves + binds on the background
    /// pool before `send_prompt_with_options`. Permanent resolution failures
    /// drop the queued item (uploads cleaned up); transient failures requeue.
    fn dispatch_queued_prompt_with_attachments(
        &mut self,
        session_id: String,
        queued: QueuedPrompt,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) {
        let queued_target_agent = queued
            .agent_type
            .clone()
            .unwrap_or_else(|| self.state.session_agent_type(&session_id));
        if !agent_supports_images(&queued_target_agent)
            && queued.attachments.iter().any(|item| item.is_image)
        {
            self.cleanup_unreferenced_upload_attachments(&queued.attachments, cx);
            self.state.session_errors.insert(
                session_id,
                "Đã bỏ qua tin nhắn chờ: Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh."
                    .to_string(),
            );
            self.sync_inbox_list(false);
            self.sync_composer_state(cx);
            cx.notify();
            return;
        }
        let Some(workspace_path) = find_session_workspace_path(&self.state, &session_id) else {
            self.state.requeue_prompt_front(&session_id, queued);
            self.sync_queued_sessions_to_server();
            self.state.session_errors.insert(
                session_id,
                "Không thể gửi tin nhắn chờ: không có đường dẫn workspace hợp lệ.".to_string(),
            );
            self.sync_inbox_list(false);
            cx.notify();
            return;
        };
        let Some(store) = self.settings_store.clone() else {
            self.state.requeue_prompt_front(&session_id, queued);
            self.sync_queued_sessions_to_server();
            self.state.session_errors.insert(
                session_id,
                "Không thể gửi tin nhắn chờ: kho lưu trữ đính kèm không khả dụng.".to_string(),
            );
            self.sync_inbox_list(false);
            cx.notify();
            return;
        };
        self.state
            .dispatching_queued_sessions
            .insert(session_id.clone());
        let hub_db = self.paths.hub_db.clone();
        let paths = self.paths.clone();
        let session_for_load = self
            .state
            .snapshot
            .sessions
            .iter()
            .chain(self.state.synthetic_sessions.values())
            .find(|sess| sess.id == session_id)
            .cloned();
        let queued_prompt = queued.prompt.clone();
        let queued_model = queued.model.clone();
        let queued_attachments = queued.attachments.clone();
        cx.spawn(async move |this, cx| {
            let prepared = cx
                .background_executor()
                .spawn({
                    let store = Arc::clone(&store);
                    let hub_db = hub_db.clone();
                    let workspace_path = workspace_path.clone();
                    let session_id_bg = session_id.clone();
                    let prompt_bg = queued_prompt.clone();
                    let attachments = queued_attachments.clone();
                    let session_for_load = session_for_load.clone();
                    let paths = paths.clone();
                    async move {
                        let resolved = resolve_prompt_attachments(
                            Some(&store),
                            Some(&hub_db),
                            Some(&workspace_path),
                            &attachments,
                            None,
                            None,
                            Some(&session_id_bg),
                            None,
                        )
                        .map_err(|err| (is_permanent_attachment_error(&err), err.to_string()))?;
                        let baseline = match session_for_load.as_ref() {
                            Some(sess) => {
                                load_session_messages_with_store(&paths, sess, Some(store.as_ref()))
                                    .map(|msgs| {
                                        msgs.iter()
                                            .filter(|m| m.role == "user" && !m.is_branch_context)
                                            .count()
                                    })
                                    .unwrap_or(0)
                            }
                            None => 0,
                        };
                        let dispatched_content = build_acp_prompt_text(&prompt_bg, &resolved);
                        let binding = MessageAttachmentBinding {
                            session_id: session_id_bg.clone(),
                            clean_content: prompt_bg.clone(),
                            dispatched_content,
                            baseline_user_count: baseline,
                            attachments: resolved
                                .iter()
                                .map(|item| item.attachment.clone())
                                .collect(),
                            created_at_ms: now_epoch_ms(),
                            ..Default::default()
                        };
                        let binding_id = record_message_attachment_binding(&store, binding)
                            .map_err(|err| {
                                (is_permanent_attachment_error(&err), err.to_string())
                            })?;
                        Ok::<_, (bool, String)>((resolved, binding_id))
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.dispatching_queued_sessions.remove(&session_id);
                let (resolved, binding_id) = match prepared {
                    Ok(pair) => pair,
                    Err((permanent, err_msg)) => {
                        if permanent {
                            // Drop the queued item; sweep unreferenced uploads.
                            view.cleanup_unreferenced_upload_attachments(&queued_attachments, cx);
                            view.state
                                .session_errors
                                .insert(session_id, format!("Đã bỏ qua tin nhắn chờ: {err_msg}"));
                        } else {
                            view.state.requeue_prompt_front(&session_id, queued);
                            view.sync_queued_sessions_to_server();
                            view.state.session_errors.insert(
                                session_id,
                                format!("Không thể gửi tin nhắn chờ: {err_msg}"),
                            );
                        }
                        view.sync_inbox_list(false);
                        view.sync_composer_state(cx);
                        cx.notify();
                        return;
                    }
                };
                let send_agent = queued
                    .agent_type
                    .clone()
                    .unwrap_or_else(|| view.state.session_agent_type(&session_id));
                let queued_send_model = if agent_model_locked(&send_agent) {
                    None
                } else {
                    queued_model.clone()
                };
                let Some(session_obj) = session_for_load.clone() else {
                    view.state.requeue_prompt_front(&session_id, queued);
                    view.sync_queued_sessions_to_server();
                    view.state
                        .session_errors
                        .insert(session_id, "Không tìm thấy phiên làm việc.".to_string());
                    view.sync_inbox_list(false);
                    view.sync_composer_state(cx);
                    cx.notify();
                    return;
                };
                let acp = Arc::clone(&view.acp);
                let paths = view.paths.clone();
                let store_opt = view.settings_store.clone();
                let rollback_store = store_opt.clone();
                let rollback_sid = session_id.clone();
                let rollback_bid = binding_id.clone();
                let on_peer_create_failed = if !rollback_bid.is_empty() {
                    rollback_store.map(|store_cb| {
                        Box::new(move |_err: String| {
                            let _ = remove_message_attachment_binding(
                                &store_cb,
                                &rollback_sid,
                                &rollback_bid,
                            );
                        }) as Box<dyn FnOnce(String) + Send>
                    })
                } else {
                    None
                };
                let prompt_bg = queued_prompt.clone();
                let resolved_bg = resolved.clone();
                let sid_done = session_id.clone();
                let bid_done = binding_id.clone();
                cx.spawn(async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            dispatch_session_prompt(
                                &acp,
                                &paths,
                                store_opt.as_ref(),
                                HandoffDispatchRequest {
                                    session: session_obj,
                                    target_agent: send_agent,
                                    prompt: prompt_bg,
                                    model: queued_send_model,
                                    settings_default_model: None,
                                    attachments: resolved_bg,
                                    now_ms,
                                    on_peer_create_failed,
                                },
                            )
                        })
                        .await;
                    let _ = this.update(cx, |view, cx| match res {
                        Ok(outcome) => {
                            view.state.session_errors.remove(&sid_done);
                            let baseline_user_count = view
                                .state
                                .messages_by_session
                                .get(&sid_done)
                                .map(|msgs| crate::state::count_non_branch_user_messages(msgs));
                            view.state
                                .streaming_turns
                                .entry(sid_done.clone())
                                .or_insert_with(|| StreamingTurn {
                                    user_prompt: queued_prompt.clone(),
                                    started_at_ms: now_ms,
                                    attachments: resolved
                                        .iter()
                                        .map(|item| item.attachment.clone())
                                        .collect(),
                                    baseline_user_count,
                                    ..StreamingTurn::default()
                                });
                            let store_for_bind = view.settings_store.clone();
                            let sid_for_bind = sid_done.clone();
                            let upload_ids: Vec<String> = resolved
                                .iter()
                                .filter(|item| item.attachment.kind == ATTACHMENT_KIND_UPLOAD)
                                .map(|item| item.attachment.id.clone())
                                .collect();
                            if !upload_ids.is_empty()
                                && let Some(store) = store_for_bind
                            {
                                cx.background_executor()
                                    .spawn(async move {
                                        let _ = bind_attachments_to_session(
                                            &store,
                                            &sid_for_bind,
                                            &upload_ids,
                                        );
                                    })
                                    .detach();
                            }
                            if view.state.new_session_draft.is_none()
                                && view.state.selected_session_id.as_deref()
                                    == Some(sid_done.as_str())
                            {
                                if view.state.chat_view_mode == ChatViewMode::Diff {
                                    view.state.set_chat_view_mode(ChatViewMode::Chat);
                                }
                                view.sync_chat_list_reset();
                            }
                            if outcome.is_multi_agent {
                                if let Some(handle) = &view.server_handle {
                                    handle.broadcast_resync();
                                }
                                view.reload(cx);
                            }
                            view.sync_inbox_list(false);
                            view.sync_composer_state(cx);
                            view.sync_queued_sessions_to_server();
                            cx.notify();
                        }
                        Err(err) => {
                            if !bid_done.is_empty()
                                && let Some(store) = view.settings_store.clone()
                            {
                                let sid_rb = sid_done.clone();
                                let bid_rb = bid_done.clone();
                                cx.background_executor()
                                    .spawn(async move {
                                        let _ = remove_message_attachment_binding(
                                            &store, &sid_rb, &bid_rb,
                                        );
                                    })
                                    .detach();
                            }
                            view.state.requeue_prompt_front(&sid_done, queued);
                            view.sync_queued_sessions_to_server();
                            view.state
                                .session_errors
                                .insert(sid_done, format!("Không thể gửi tin nhắn chờ: {err}"));
                            view.sync_inbox_list(false);
                            view.sync_composer_state(cx);
                            cx.notify();
                        }
                    });
                })
                .detach();
            });
        })
        .detach();
    }

    fn handle_send_queued_now(
        &mut self,
        session_id: String,
        queue_id: u64,
        cx: &mut Context<Self>,
    ) {
        if self.state.is_local_turn_active(&session_id) {
            return;
        }
        if self.state.has_active_workflow_for_session(&session_id) {
            self.state.session_errors.insert(
                session_id,
                format_metadata_error(&MetadataError::Conflict {
                    code: "session_in_workflow",
                    message: "Session is attached to an active workflow".to_string(),
                }),
            );
            self.sync_inbox_list(false);
            cx.notify();
            return;
        }
        if let Some(handle) = self.server_handle.clone() {
            if !self.wf_queue_guard_in_flight.insert(session_id.clone()) {
                return;
            }
            let engine = handle.workflow_engine();
            let sid_bg = session_id.clone();
            cx.spawn(async move |this, cx| {
                let engine_active = cx
                    .background_executor()
                    .spawn(async move { engine.has_active_run_for_session(&sid_bg) })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.wf_queue_guard_in_flight.remove(&session_id);
                    if should_retain_queued_prompt_on_workflow_guard(
                        view.state.has_active_workflow_for_session(&session_id),
                        Some(engine_active),
                    ) {
                        view.state.session_errors.insert(
                            session_id,
                            format_metadata_error(&MetadataError::Conflict {
                                code: "session_in_workflow",
                                message: "Session is attached to an active workflow".to_string(),
                            }),
                        );
                        view.refresh_workflows_from_engine(cx);
                        view.sync_inbox_list(false);
                        cx.notify();
                        return;
                    }
                    if !view.state.is_local_turn_active(&session_id)
                        && let Some(queued) =
                            view.state.take_queued_prompt_by_id(&session_id, queue_id)
                    {
                        view.dispatch_queued_prompt_to_acp(session_id, queued, now_epoch_ms(), cx);
                    }
                });
            })
            .detach();
            return;
        }
        let Some(queued) = self.state.take_queued_prompt_by_id(&session_id, queue_id) else {
            return;
        };
        self.dispatch_queued_prompt_to_acp(session_id, queued, now_epoch_ms(), cx);
    }

    fn handle_edit_queued_prompt(
        &mut self,
        session_id: String,
        queue_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(queued) = self.state.take_queued_prompt_by_id(&session_id, queue_id) else {
            return;
        };
        self.sync_queued_sessions_to_server();

        // Pre-check attachment merge feasibility before touching the composer
        // so an over-cap merge refuses the edit and restores the queue item.
        let draft_key = current_attachment_draft_key(&self.state);
        if !queued.attachments.is_empty()
            && let Some(key) = draft_key.as_deref()
        {
            let existing_atts = ready_prompt_attachments(&composer_attachment_items(&self.state));
            let merged_atts = match merge_queued_attachments(&existing_atts, &queued.attachments) {
                Ok(merged) => merged,
                Err(err) => {
                    self.state.requeue_prompt_front(&session_id, queued);
                    self.sync_queued_sessions_to_server();
                    self.state
                        .session_errors
                        .insert(session_id, err.to_string());
                    self.sync_inbox_list(false);
                    cx.notify();
                    return;
                }
            };
            self.state.attachments.clear_key(key);
            for att in merged_atts {
                let _ = self
                    .state
                    .attachments
                    .add_ready_item(key, composer_item_from_prompt_attachment(&att));
            }
        }

        let existing = self.composer.read(cx).content().to_string();
        let merged = WorkspaceState::merge_queued_prompt_into_draft(&existing, &queued.prompt);
        self.composer.update(cx, |composer, cx| {
            composer.restore_text(merged, cx);
        });
        if let Some(model) = queued.model {
            self.state
                .selected_model_by_session
                .insert(session_id, model);
        }
        self.state.close_composer_pickers();
        let focus_handle = self.composer.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    fn handle_remove_queued_prompt(
        &mut self,
        session_id: String,
        queue_id: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(removed) = self.state.take_queued_prompt_by_id(&session_id, queue_id) {
            self.sync_queued_sessions_to_server();
            self.cleanup_unreferenced_upload_attachments(&removed.attachments, cx);
            cx.notify();
        }
    }

    fn handle_clear_queued_prompts(&mut self, session_id: String, cx: &mut Context<Self>) {
        let removed_attachments: Vec<PromptAttachment> = self
            .state
            .queued_prompts
            .get(&session_id)
            .map(|queue| {
                queue
                    .iter()
                    .flat_map(|prompt| prompt.attachments.iter().cloned())
                    .collect()
            })
            .unwrap_or_default();
        self.state.clear_queued_prompts(&session_id);
        self.sync_queued_sessions_to_server();
        self.cleanup_unreferenced_upload_attachments(&removed_attachments, cx);
        cx.notify();
    }

    // ---------- Prompt attachments & `@` workspace mentions ----------

    /// Surfaces an attachment-related error on the active composer surface
    /// (session error banner for chat, load error banner for drafts).
    fn report_attachment_error(&mut self, message: String) {
        if self.state.new_session_draft.is_none()
            && let Some(sid) = self.state.selected_session_id.clone()
        {
            self.state.session_errors.insert(sid, message);
            return;
        }
        self.state.load_error = Some(message);
    }

    /// Deletes draft upload attachments that are no longer referenced by any
    /// composer chip or remaining queued prompt. Best-effort on the bg pool.
    fn cleanup_unreferenced_upload_attachments(
        &self,
        removed: &[PromptAttachment],
        cx: &mut Context<Self>,
    ) {
        let ids = unreferenced_draft_upload_ids(
            &self.state.attachments,
            &self.state.queued_prompts,
            removed,
        );
        if ids.is_empty() {
            return;
        }
        let Some(store) = self.settings_store.clone() else {
            return;
        };
        cx.background_executor()
            .spawn(async move {
                for id in ids {
                    let _ = delete_draft_attachment(&store, &id);
                }
            })
            .detach();
    }

    /// Deletes the subset of `candidate_ids` that no live attachment holder
    /// (composer chips, queued prompts, workflow step drafts) and no in-flight
    /// workflow submit still references. Used when a step-editor attachment
    /// chip is removed.
    pub(crate) fn cleanup_unreferenced_step_upload_ids(
        &self,
        candidate_ids: &[String],
        cx: &mut Context<Self>,
    ) {
        if candidate_ids.is_empty() {
            return;
        }
        let referenced = self.state.referenced_attachment_upload_ids();
        let in_flight = &self.state.workflows.in_flight_upload_ids;
        let ids: Vec<String> = candidate_ids
            .iter()
            .filter(|id| !id.is_empty() && !referenced.contains(*id) && !in_flight.contains(*id))
            .cloned()
            .collect();
        if ids.is_empty() {
            return;
        }
        let Some(store) = self.settings_store.clone() else {
            return;
        };
        cx.background_executor()
            .spawn(async move {
                for id in ids {
                    let _ = delete_draft_attachment(&store, &id);
                }
            })
            .detach();
    }

    /// Best-effort deletes `Draft` uploads created inside workflow step
    /// editors (`created_draft_upload_ids`) that are no longer referenced by
    /// any live holder — invoked on modal close/cancel and run-editor close.
    /// IDs still referenced elsewhere stay tracked for a later cleanup pass.
    pub(crate) fn cleanup_step_attachment_draft_uploads(&mut self, cx: &mut Context<Self>) {
        if self
            .state
            .workflows
            .step_attachment_ui
            .created_draft_upload_ids
            .is_empty()
        {
            return;
        }
        let referenced = self.state.referenced_attachment_upload_ids();
        let in_flight = self.state.workflows.in_flight_upload_ids.clone();
        let mut deletable = Vec::new();
        self.state
            .workflows
            .step_attachment_ui
            .created_draft_upload_ids
            .retain(|id| {
                if referenced.contains(id) || in_flight.contains(id) {
                    true
                } else {
                    deletable.push(id.clone());
                    false
                }
            });
        if deletable.is_empty() {
            return;
        }
        let Some(store) = self.settings_store.clone() else {
            return;
        };
        cx.background_executor()
            .spawn(async move {
                for id in deletable {
                    let _ = delete_draft_attachment(&store, &id);
                }
            })
            .detach();
        self.sync_protected_attachment_ids();
    }

    /// Removes one composer attachment chip; draft uploads are deleted from
    /// `state.db` when no other chip/queue entry still references them.
    fn handle_remove_attachment_chip(&mut self, client_id: u64, cx: &mut Context<Self>) {
        let Some(key) = current_attachment_draft_key(&self.state) else {
            return;
        };
        let Some(item) = self.state.attachments.remove_item(&key, client_id) else {
            return;
        };
        if item.is_upload_attachment()
            && let Some(att) = item.attachment
        {
            let removed = [att];
            self.cleanup_unreferenced_upload_attachments(&removed, cx);
        }
        self.sync_composer_state(cx);
        cx.notify();
    }

    /// Queues local files (picker or drop) for upload into `state.db` as Draft
    /// attachments, then adds Ready/Error chips under the active draft key.
    fn queue_local_file_uploads(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() || !self.state.composer_eligibility().is_editable() {
            return;
        }
        let Some(key) = current_attachment_draft_key(&self.state) else {
            return;
        };
        let Some(store) = self.settings_store.clone() else {
            self.report_attachment_error("Kho lưu trữ đính kèm không khả dụng.".to_string());
            cx.notify();
            return;
        };
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let file_name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| "attachment".to_string());
            let store = Arc::clone(&store);
            let key = key.clone();
            let chip_name = file_name.clone();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn({
                        let path = path.clone();
                        let file_name = file_name.clone();
                        async move {
                            let bytes = {
                                let file = std::fs::File::open(&path).map_err(|err| {
                                    format!("Không thể đọc tệp {:?}: {err}", path.display())
                                })?;
                                let mut buf = Vec::new();
                                file.take(MAX_IMAGE_ATTACHMENT_BYTES as u64 + 1)
                                    .read_to_end(&mut buf)
                                    .map_err(|err| {
                                        format!("Không thể đọc tệp {:?}: {err}", path.display())
                                    })?;
                                buf
                            };
                            save_uploaded_attachment(&store, &file_name, &bytes, now_epoch_ms())
                                .map_err(|err| err.to_string())
                        }
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    match result {
                        Ok(rec) => {
                            let item = ComposerAttachmentItem::ready_upload(
                                0,
                                rec.attachment.clone(),
                                Some(PathBuf::from(&rec.disk_path)),
                            );
                            if let Err(err) = view.state.attachments.add_ready_item(&key, item) {
                                view.report_attachment_error(err.to_string());
                            }
                        }
                        Err(err) => {
                            let _ = view.state.attachments.add_error_item(
                                &key,
                                chip_name.clone(),
                                err.clone(),
                                false,
                                0,
                            );
                        }
                    }
                    view.sync_composer_state(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// `＋ Tệp` picker: opens the native file dialog and queues selections.
    pub(crate) fn handle_pick_attachment_files(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.composer_eligibility().is_editable() {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Chọn tệp đính kèm".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = cx.background_executor().spawn(rx).await;
            let _ = this.update_in(cx, |view, _window, cx| match picked {
                Ok(Ok(Some(paths))) => view.queue_local_file_uploads(paths, cx),
                Ok(Err(err)) => {
                    view.report_attachment_error(format!("Không thể mở hộp thoại chọn tệp: {err}"));
                    cx.notify();
                }
                _ => {}
            });
        })
        .detach();
    }

    /// `@ File` toolbar button: inserts `@` at the composer cursor (with a
    /// separating space when the preceding char needs a boundary, and a
    /// trailing space when the next char would block the query scan) so the
    /// workspace-file mention popup opens immediately.
    pub(crate) fn handle_insert_at_mention_trigger(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.composer_eligibility().is_editable() {
            return;
        }
        let (content, cursor) = {
            let view = self.composer.read(cx);
            (view.content().to_string(), view.cursor_offset())
        };
        let mut cursor = cursor.min(content.len());
        while cursor > 0 && !content.is_char_boundary(cursor) {
            cursor = cursor.saturating_sub(1);
        }
        let needs_space_before = !is_valid_preceding_boundary(&content, cursor);
        let needs_space_after = content[cursor..]
            .chars()
            .next()
            .is_some_and(is_base_query_char);
        let mut insertion = String::with_capacity(3);
        if needs_space_before {
            insertion.push(' ');
        }
        insertion.push('@');
        let new_cursor = cursor.saturating_add(insertion.len());
        if needs_space_after {
            insertion.push(' ');
        }
        self.composer.update(cx, |composer, cx| {
            composer.replace_byte_range(cursor..cursor, &insertion, Some(new_cursor), cx);
        });
        let focus_handle = self.composer.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
    }

    /// Drag-and-drop of files onto Column 3.
    pub(crate) fn handle_external_file_drop(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        self.queue_local_file_uploads(paths.to_vec(), cx);
    }

    /// Cmd+V image clipboard -> saved as `clipboard-image.<ext>` upload.
    fn handle_composer_paste_image(
        &mut self,
        image: Image,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file_name = match image.format {
            ImageFormat::Png => "clipboard-image.png",
            ImageFormat::Jpeg => "clipboard-image.jpg",
            ImageFormat::Webp => "clipboard-image.webp",
            ImageFormat::Gif => "clipboard-image.gif",
            _ => {
                self.report_attachment_error(
                    "Định dạng ảnh trong clipboard không được hỗ trợ (chỉ PNG/JPEG/WebP/GIF)."
                        .to_string(),
                );
                cx.notify();
                return;
            }
        };
        let Some(key) = current_attachment_draft_key(&self.state) else {
            return;
        };
        let Some(store) = self.settings_store.clone() else {
            self.report_attachment_error("Kho lưu trữ đính kèm không khả dụng.".to_string());
            cx.notify();
            return;
        };
        let bytes = image.bytes;
        let name = file_name.to_string();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let store = Arc::clone(&store);
                    let name = name.clone();
                    let bytes = bytes.clone();
                    async move {
                        save_uploaded_attachment(&store, &name, &bytes, now_epoch_ms())
                            .map_err(|err| err.to_string())
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(rec) => {
                        let item = ComposerAttachmentItem::ready_upload(
                            0,
                            rec.attachment.clone(),
                            Some(PathBuf::from(&rec.disk_path)),
                        );
                        if let Err(err) = view.state.attachments.add_ready_item(&key, item) {
                            view.report_attachment_error(err.to_string());
                        }
                    }
                    Err(err) => {
                        let _ = view.state.attachments.add_error_item(
                            &key,
                            name.clone(),
                            err.clone(),
                            true,
                            bytes.len() as i64,
                        );
                    }
                }
                view.sync_composer_state(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Composer content/cursor observer: drives the unified `/`, `@`, `#`, `$`
    /// prompt mention popup and triggers background workspace-file lookup for `@`.
    fn handle_composer_content_changed(
        &mut self,
        composer: &Entity<ComposerView>,
        cx: &mut Context<Self>,
    ) {
        let (content, cursor) = {
            let view = composer.read(cx);
            (view.content().to_string(), view.cursor_offset())
        };
        self.state
            .prompt_mention_popup
            .sync_from_composer(&content, cursor);

        let mut fetch_seq: Option<u64> = None;
        if let Some(q) = self.state.prompt_mention_popup.query.clone()
            && q.trigger == crate::prompt_mention_picker::PromptMentionTrigger::At
            && composer_workspace_path(&self.state).is_some()
        {
            let popup = &mut self.state.attachments.at_mention;
            let same_query =
                popup.query.as_ref().map(|prev| prev.query.as_str()) == Some(q.query.as_str());
            popup.query = Some(ActiveAtMentionQuery {
                start_byte: q.start_byte,
                end_byte: q.end_byte,
                query: q.query,
            });
            if !(same_query && (popup.loading || !popup.items.is_empty() || popup.error.is_some()))
            {
                popup.loading = true;
                popup.error = None;
                popup.request_seq = popup.request_seq.saturating_add(1);
                fetch_seq = Some(popup.request_seq);
            }
        } else if self.state.attachments.at_mention.query.is_some() {
            self.state.attachments.at_mention.dismiss();
        }

        let sections_res = if self.state.prompt_mention_popup.is_open() {
            self.state
                .build_prompt_mention_sections_for_composer(&content)
        } else {
            crate::prompt_mention_picker::PromptMentionSectionsResult::default()
        };
        let has_explicit_tab = self
            .state
            .prompt_mention_popup
            .query
            .as_ref()
            .is_some_and(|q| {
                q.trigger == crate::prompt_mention_picker::PromptMentionTrigger::Slash
                    && sections_res.available_categories.len() >= 2
                    && self.state.prompt_mention_popup.filter_tab
                        != crate::prompt_mention_picker::PromptMentionFilterTab::All
            });
        let loading_files = self
            .state
            .prompt_mention_popup
            .query
            .as_ref()
            .is_some_and(|q| {
                q.trigger == crate::prompt_mention_picker::PromptMentionTrigger::At
                    && self.state.attachments.at_mention.loading
            });
        let capture = self.state.prompt_mention_popup.is_open()
            && (!sections_res.flat_items.is_empty() || has_explicit_tab || loading_files);

        self.composer.update(cx, |composer, _cx| {
            composer.set_popup_capture(capture);
        });
        if let Some(seq) = fetch_seq {
            self.fetch_at_mention_files(seq, cx);
        }
        cx.notify();
    }

    /// Runs `list_workspace_files` on the background pool for the active `@`
    /// query; stale responses (newer keystroke or dismissed popup) are dropped.
    fn fetch_at_mention_files(&mut self, seq: u64, cx: &mut Context<Self>) {
        let Some(workspace_path) = composer_workspace_path(&self.state) else {
            let popup = &mut self.state.attachments.at_mention;
            if popup.request_seq == seq {
                popup.loading = false;
                popup.error = Some("Không có workspace hợp lệ để liệt kê tệp.".to_string());
            }
            cx.notify();
            return;
        };
        let query_text = self
            .state
            .attachments
            .at_mention
            .query
            .as_ref()
            .map(|q| q.query.clone())
            .unwrap_or_default();
        let cache = Arc::clone(&self.workspace_file_cache);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let cache = Arc::clone(&cache);
                    let workspace_path = workspace_path.clone();
                    let query_text = query_text.clone();
                    async move {
                        list_workspace_files(&cache, &workspace_path, &query_text, 30, None, None)
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let popup = &mut view.state.attachments.at_mention;
                let still_current = popup.request_seq == seq
                    && popup.query.as_ref().map(|q| q.query.as_str()) == Some(query_text.as_str());
                if !still_current {
                    return;
                }
                popup.loading = false;
                match result {
                    Ok(resp) => {
                        popup.items = resp.files;
                        popup.truncated = resp.truncated;
                        popup.selected_index = 0;
                        popup.error = None;
                    }
                    Err(err) => {
                        popup.items.clear();
                        popup.truncated = false;
                        popup.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Up/Down inside the unified prompt mention popup (routed via composer popup capture).
    fn handle_prompt_mention_navigate(&mut self, delta: i32, cx: &mut Context<Self>) {
        let content = self.composer.read(cx).content().to_string();
        let count = self
            .state
            .build_prompt_mention_sections_for_composer(&content)
            .flat_items
            .len();
        self.state.prompt_mention_popup.move_selection(delta, count);
        cx.notify();
    }

    /// Enter/Tab/click inside the unified prompt mention popup (`/`, `@`, `#`, `$`).
    fn handle_prompt_mention_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let content = self.composer.read(cx).content().to_string();
        let query = self.state.prompt_mention_popup.query.clone();
        let sections = self
            .state
            .build_prompt_mention_sections_for_composer(&content);
        let selected_item = if sections.flat_items.is_empty() {
            None
        } else {
            let idx = self
                .state
                .prompt_mention_popup
                .selected_index
                .min(sections.flat_items.len().saturating_sub(1));
            Some(sections.flat_items[idx].clone())
        };
        let (Some(query), Some(item)) = (query, selected_item) else {
            self.state.prompt_mention_popup.dismiss();
            self.state.attachments.at_mention.dismiss();
            self.composer.update(cx, |composer, _cx| {
                composer.set_popup_capture(false);
            });
            cx.notify();
            return;
        };

        let applied =
            crate::prompt_mention_picker::apply_prompt_mention_selection(&content, &query, &item);
        let old_len = content.len();
        self.composer.update(cx, |composer, cx| {
            composer.replace_byte_range(
                0..old_len,
                &applied.new_text,
                Some(applied.new_cursor_byte),
                cx,
            );
        });

        match applied.effect {
            crate::prompt_mention_picker::PromptMentionSelectionEffect::None => {}
            crate::prompt_mention_picker::PromptMentionSelectionEffect::ApplySkillBinding(
                skill_name,
            ) => {
                self.apply_skill_model_binding_on_select(&skill_name, cx);
            }
            crate::prompt_mention_picker::PromptMentionSelectionEffect::AttachWorkflowTemplate(
                template_id,
            ) => {
                if let Some(tpl) = self
                    .state
                    .workflows
                    .templates
                    .iter()
                    .find(|t| t.id == template_id)
                    .cloned()
                {
                    self.state.workflows.set_attach(Some(
                        crate::workflow_state::WorkflowAttachDraft::from_template(&tpl),
                    ));
                }
            }
            crate::prompt_mention_picker::PromptMentionSelectionEffect::RunScript(script_id) => {
                self.reload_scripts_from_store();
                if let Some(def) = self
                    .state
                    .scripts
                    .scripts
                    .iter()
                    .find(|s| s.id == script_id)
                    .cloned()
                {
                    self.open_scripts_modal(window, cx);
                    self.handle_scripts_run(def, cx);
                }
            }
            crate::prompt_mention_picker::PromptMentionSelectionEffect::AttachWorkspaceFile(
                entry,
            ) => {
                if let Some(key) = current_attachment_draft_key(&self.state) {
                    let existing = self.state.attachments.items_for_key(&key).to_vec();
                    if !has_workspace_attachment_for(&existing, &entry.rel_path) {
                        let att = ComposerAttachmentItem::ready_workspace(0, &entry);
                        if self.state.attachments.add_ready_item(&key, att).is_err() {
                            self.report_attachment_error(format!(
                                "Tối đa {} tệp đính kèm mỗi tin nhắn",
                                agent_desk_core::attachments::MAX_PROMPT_ATTACHMENTS
                            ));
                        }
                    }
                }
            }
        }

        self.state.prompt_mention_popup.reset();
        self.state.attachments.at_mention.dismiss();
        self.composer.update(cx, |composer, _cx| {
            composer.set_popup_capture(false);
        });
        window.focus(self.composer.read(cx).focus_handle());
        self.sync_composer_state(cx);
        cx.notify();
    }

    /// Opens the independent image lightbox overlay for a resolved local image
    /// path. Unlike a modal, it never closes `active_modal` or the run editor.
    pub(crate) fn open_image_lightbox(
        &mut self,
        path: PathBuf,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        self.state.open_image_lightbox(path, name);
        cx.notify();
    }

    /// Dismisses only the image lightbox overlay (Escape / backdrop / close).
    pub(crate) fn close_image_lightbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.image_lightbox.is_none() {
            return;
        }
        self.state.close_image_lightbox();
        self.restore_previous_focus(window, cx);
        cx.notify();
    }

    /// Resolves the local image path for an attachment chip/message thumbnail
    /// using the active composer/session workspace.
    pub(crate) fn local_image_path_for(
        &self,
        att: &PromptAttachment,
        workspace_path: Option<&str>,
    ) -> Option<PathBuf> {
        resolve_local_image_path(
            self.settings_store.as_deref(),
            Some(&self.paths.hub_db),
            workspace_path,
            att,
            None,
            None,
        )
    }

    fn active_composer_agent_type(&self) -> AgentType {
        self.state.active_composer_agent_type()
    }

    fn clear_model_search_input(&mut self, cx: &mut Context<Self>) {
        self.state.model_picker_search.clear();
        self.model_picker_nav_index = None;
        self.model_search_input.update(cx, |input, cx| {
            if !input.content().is_empty() {
                input.restore_text(String::new(), cx);
            }
        });
    }

    pub(crate) fn current_model_picker_options(&self) -> Vec<crate::menu_nav::ModelPickerOption> {
        let active_agent = self.state.active_composer_agent_type();
        let is_model_locked = agent_model_locked(&active_agent);
        let search_query = self.state.model_picker_search.as_str();
        let has_search_query = !search_query.trim().is_empty();
        let models = self.state.models_for_agent(&active_agent);
        let filtered_ids: Vec<String> = WorkspaceState::filter_agent_models(models, search_query)
            .into_iter()
            .map(|m| m.id.clone())
            .collect();
        crate::menu_nav::build_model_picker_options(
            is_model_locked,
            has_search_query,
            &filtered_ids,
        )
    }

    fn reset_model_picker_nav_index(&mut self) {
        let options = self.current_model_picker_options();
        let has_explicit_override = if self.state.new_session_draft.is_some() {
            self.state.draft_selected_model.is_some()
        } else {
            self.state
                .selected_session_id
                .as_deref()
                .is_some_and(|sid| self.state.selected_model_by_session.contains_key(sid))
        };
        let active_effective = self.state.effective_model_for_active();
        self.model_picker_nav_index = crate::menu_nav::initial_model_picker_index(
            &options,
            has_explicit_override,
            active_effective.as_deref(),
        );
        if let Some(ix) = self.model_picker_nav_index {
            let offset = usize::from(self.state.models_refresh_error.is_some());
            self.model_picker_scroll
                .scroll_to_item(ix.saturating_add(offset));
        }
    }

    fn focus_model_picker_target(&self, window: &mut Window, cx: &mut Context<Self>) {
        let active_agent = self.state.active_composer_agent_type();
        if !agent_model_locked(&active_agent)
            && !self.state.models_for_agent(&active_agent).is_empty()
        {
            let handle = self.model_search_input.read(cx).focus_handle().clone();
            window.focus(&handle);
        } else {
            window.focus(&self.focus_handle);
        }
    }

    pub(crate) fn handle_model_picker_navigate(&mut self, delta: i32, cx: &mut Context<Self>) {
        if !self.state.agent_picker_open && !self.state.model_picker_open {
            return;
        }
        let options = self.current_model_picker_options();
        let mask = vec![true; options.len()];
        let next =
            crate::menu_nav::move_selectable_index(self.model_picker_nav_index, &mask, delta);
        self.model_picker_nav_index = next;
        if let Some(ix) = next {
            let offset = usize::from(self.state.models_refresh_error.is_some());
            self.model_picker_scroll
                .scroll_to_item(ix.saturating_add(offset));
        }
        cx.notify();
    }

    pub(crate) fn handle_cycle_agent_picker_tab(
        &mut self,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.agent_picker_open {
            return;
        }
        let active_agent = self.state.active_composer_agent_type();
        let agents: Vec<AgentType> = [
            AgentType::Antigravity,
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::Cline,
            AgentType::Cursor,
            AgentType::Devin,
        ]
        .into_iter()
        .filter(|a| self.state.is_agent_enabled(a) || *a == active_agent)
        .collect();
        let Some(cur_idx) = agents.iter().position(|a| *a == active_agent) else {
            return;
        };
        let delta = if shift { -1 } else { 1 };
        let Some(next_idx) = crate::menu_nav::cycle_index(agents.len(), cur_idx, delta) else {
            return;
        };
        if next_idx == cur_idx {
            return;
        }
        let next_agent = agents[next_idx].clone();
        self.handle_set_session_target_agent(next_agent, cx);
        if self.state.agent_picker_open || self.state.model_picker_open {
            self.focus_model_picker_target(window, cx);
        }
    }

    pub(crate) fn handle_submit_model_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_agent = self.state.active_composer_agent_type();
        if agent_model_locked(&active_agent) {
            return;
        }
        let options = self.current_model_picker_options();
        let mask = vec![true; options.len()];
        let Some(idx) = crate::menu_nav::clamp_selectable_index(self.model_picker_nav_index, &mask)
        else {
            return;
        };
        match options.get(idx) {
            Some(crate::menu_nav::ModelPickerOption::Default) => {
                self.handle_select_model(None, window, cx);
            }
            Some(crate::menu_nav::ModelPickerOption::Model(id)) => {
                self.handle_select_model(Some(id.clone()), window, cx);
            }
            None => {}
        }
    }

    fn handle_toggle_agent_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_locked_draft = self.state.new_session_draft.as_ref().is_some_and(|draft| {
            draft.parent_session_id.is_some() || draft.branch_source.is_some()
        });
        if !self.state.composer_eligibility().is_editable() || is_locked_draft {
            return;
        }
        self.composer_plus_menu_open = false;
        self.composer_thread_menu_open = false;
        self.composer_draft_project_menu_open = false;
        self.menu_nav_index = None;
        self.state.toggle_agent_picker();
        self.clear_model_search_input(cx);
        if self.state.agent_picker_open {
            self.reset_model_picker_nav_index();
            self.focus_model_picker_target(window, cx);
        }
        cx.notify();
    }

    fn handle_set_session_target_agent(&mut self, agent: AgentType, cx: &mut Context<Self>) {
        if self.state.new_session_draft.is_some() {
            let keep_open = self.state.agent_picker_open || self.state.model_picker_open;
            self.handle_set_draft_agent_type(agent, cx);
            if keep_open && !agent_model_locked(&self.active_composer_agent_type()) {
                self.state.agent_picker_open = true;
                self.state.model_picker_open = false;
            }
            self.clear_model_search_input(cx);
            if self.state.agent_picker_open || self.state.model_picker_open {
                self.reset_model_picker_nav_index();
            }
            cx.notify();
            return;
        }
        let Some(sid) = self.state.selected_session_id.clone() else {
            return;
        };
        self.state.set_session_target_agent(&sid, agent);
        self.clear_model_search_input(cx);
        if self.state.agent_picker_open || self.state.model_picker_open {
            self.reset_model_picker_nav_index();
        }
        self.sync_composer_state(cx);
        cx.notify();
    }

    fn handle_toggle_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.composer_eligibility().is_editable()
            || agent_model_locked(&self.active_composer_agent_type())
        {
            return;
        }
        self.composer_plus_menu_open = false;
        self.composer_thread_menu_open = false;
        self.composer_draft_project_menu_open = false;
        self.menu_nav_index = None;
        self.state.toggle_model_picker();
        self.clear_model_search_input(cx);
        if self.state.model_picker_open {
            self.reset_model_picker_nav_index();
            self.focus_model_picker_target(window, cx);
        }
        cx.notify();
    }

    fn resolve_probe_workspace(&self) -> Option<String> {
        if let Some(draft) = &self.state.new_session_draft {
            let p = draft.workspace_path.trim();
            if !p.is_empty() {
                return Some(p.to_string());
            }
        }
        if let Some(sess) = self.state.active_session() {
            let p = sess.workspace_path.trim();
            if !p.is_empty() {
                return Some(p.to_string());
            }
        }
        if let Some(proj) = self
            .state
            .snapshot
            .projects
            .iter()
            .map(|p| p.path.trim().to_string())
            .find(|p| !p.is_empty())
        {
            return Some(proj);
        }
        if let Some(store) = self.settings_store.as_deref()
            && let Some(dir) = store.get_default_workspace_dir().ok().flatten()
            && !dir.trim().is_empty()
        {
            return Some(dir);
        }
        std::env::var_os("HOME")
            .map(|h| std::path::PathBuf::from(h).to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty())
    }

    pub(crate) fn handle_refresh_models(&mut self, cx: &mut Context<Self>) {
        if self.state.models_refreshing {
            return;
        }
        let probe_workspace = self.resolve_probe_workspace();
        let enabled: std::collections::HashSet<AgentType> =
            self.state.enabled_agents().into_iter().collect();

        self.state.models_refreshing = true;
        self.state.models_refresh_error = None;
        cx.notify();

        let acp = Arc::clone(&self.acp);
        let store = self.settings_store.clone();
        let server_handle = self.server_handle.clone();
        let task = cx.background_executor().spawn(async move {
            let tools = agent_desk_core::coding_agent_install::detect_available_tools();
            let result =
                acp.refresh_models_with_options(probe_workspace.as_deref(), None, Some(&enabled));
            let mut save_error = None;
            if let Some(store) = store.as_deref()
                && let Err(err) = save_cached_model_catalog(store, &result.catalog)
            {
                save_error = Some(format!("Không thể lưu cache model: {err}"));
            }
            if let Some(handle) = server_handle.as_deref() {
                handle.update_models_catalog_with_statuses(
                    result.catalog.clone(),
                    result.statuses.clone(),
                );
            }
            (result, save_error, tools)
        });
        cx.spawn(async move |this, cx| {
            let (result, save_error, tools) = task.await;
            let _ = this.update(cx, |view, cx| {
                view.state.models_refreshing = false;
                view.state.models_refresh_error = save_error;
                view.state.apply_available_install_tools(tools);
                view.state
                    .apply_models_catalog_with_statuses(result.catalog, result.statuses);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_refresh_models_for_agent(
        &mut self,
        agent: AgentType,
        cx: &mut Context<Self>,
    ) {
        if self.state.models_refreshing || self.state.refreshing_agent.is_some() {
            return;
        }
        let probe_workspace = self.resolve_probe_workspace();
        self.state.refreshing_agent = Some(agent.clone());
        self.state.remote_access.agent_settings_error = None;
        cx.notify();

        let acp = Arc::clone(&self.acp);
        let store = self.settings_store.clone();
        let server_handle = self.server_handle.clone();
        let task = cx.background_executor().spawn(async move {
            let result = acp.refresh_models_for_agent(&agent, probe_workspace.as_deref());
            let mut save_error = None;
            if let Some(store) = store.as_deref()
                && let Err(err) = save_cached_model_catalog(store, &result.catalog)
            {
                save_error = Some(format!("Không thể lưu cache model: {err}"));
            }
            if let Some(handle) = server_handle.as_deref() {
                handle.update_models_catalog_with_statuses(
                    result.catalog.clone(),
                    result.statuses.clone(),
                );
            }
            (result, save_error)
        });
        cx.spawn(async move |this, cx| {
            let (result, save_error) = task.await;
            let _ = this.update(cx, |view, cx| {
                view.state.refreshing_agent = None;
                if let Some(err) = save_error {
                    view.state.remote_access.agent_settings_error = Some(err);
                }
                view.state
                    .apply_models_catalog_with_statuses(result.catalog, result.statuses);
                cx.notify();
            });
        })
        .detach();
    }

    fn persist_and_sync_coding_agent_settings(
        &mut self,
        next: agent_desk_core::coding_agents::CodingAgentSettings,
        cx: &mut Context<Self>,
    ) {
        if let Some(store) = self.settings_store.as_deref()
            && let Err(err) = store.set_coding_agent_settings(&next)
        {
            self.state.remote_access.agent_settings_error =
                Some(format!("Không thể lưu cài đặt agent: {err}"));
            cx.notify();
            return;
        }
        self.state.remote_access.agent_settings_error = None;
        self.state.apply_coding_agent_settings(next.clone());
        if let Some(handle) = self.server_handle.as_deref() {
            handle.update_coding_agent_settings(next);
        }
        cx.notify();
    }

    pub(crate) fn handle_refresh_coding_agent_quotas(
        &mut self,
        only_agent: Option<AgentType>,
        cx: &mut Context<Self>,
    ) {
        if self.state.quotas_refreshing || self.state.refreshing_quota_agent.is_some() {
            return;
        }
        if let Some(ref agent) = only_agent {
            self.state.refreshing_quota_agent = Some(agent.clone());
        } else {
            self.state.quotas_refreshing = true;
        }
        cx.notify();

        let server_handle = self.server_handle.clone();
        let task = cx.background_executor().spawn(async move {
            let home_dir = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let path_env = std::env::var_os("PATH");
            let probed = agent_desk_core::coding_agent_quota::probe_coding_agent_quotas(
                home_dir.as_deref(),
                path_env.as_deref(),
                only_agent.as_ref(),
                agent_desk_core::coding_agent_quota::current_time_ms(),
            );
            if let Some(handle) = server_handle.as_deref() {
                handle.update_coding_agent_quotas(probed.clone());
            }
            probed
        });
        cx.spawn(async move |this, cx| {
            let probed = task.await;
            let _ = this.update(cx, |view, cx| {
                view.state.quotas_refreshing = false;
                view.state.refreshing_quota_agent = None;
                view.state.apply_coding_agent_quotas(probed);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_install_agent_cli(
        &mut self,
        agent: AgentType,
        method_id: String,
        cx: &mut Context<Self>,
    ) {
        use agent_desk_core::coding_agent_install::{
            DEFAULT_INSTALL_TIMEOUT, DEFAULT_MAX_LOG_BYTES, InstallPhase, InstallState,
            TailLogBuffer, augment_install_env, current_time_ms, detect_available_tools,
            extra_bin_dirs_for_os, find_install_method_spec, run_install_spec,
        };

        if self.state.is_agent_installing(&agent) {
            return;
        }

        let host_os = std::env::consts::OS;
        let spec = match find_install_method_spec(&agent, &method_id, host_os) {
            Ok(spec) => spec,
            Err(err) => {
                self.state.remote_access.agent_settings_error = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        let Some(exec_spec) = spec.exec.clone() else {
            self.state.remote_access.agent_settings_error = Some(format!(
                "Method '{}' cannot be run automatically.",
                spec.label
            ));
            cx.notify();
            return;
        };

        let tools = detect_available_tools();
        self.state.apply_available_install_tools(tools.clone());
        if let Some(req_bin) = spec.requires_bin
            && !tools.contains(req_bin)
        {
            self.state.remote_access.agent_settings_error = Some(format!(
                "Cannot install {} via {}: '{req_bin}' is not installed.",
                agent.display_name(),
                spec.label
            ));
            cx.notify();
            return;
        }

        let started_at_ms = current_time_ms();
        self.state.remote_access.agent_settings_error = None;
        self.state.remote_access.expanded_install_agent = Some(agent.clone());
        self.state.apply_install_state(
            &agent,
            InstallState {
                phase: InstallPhase::Installing,
                method_id: Some(method_id.clone()),
                message: Some(format!(
                    "Installing {} ({})...",
                    agent.display_name(),
                    spec.label
                )),
                log: String::new(),
                started_at_ms: Some(started_at_ms),
                finished_at_ms: None,
            },
        );
        cx.notify();

        let (tx, rx) = std::sync::mpsc::channel::<InstallState>();
        let agent_for_thread = agent.clone();
        let method_for_thread = method_id.clone();
        let label = spec.label;

        std::thread::spawn(move || {
            let base_env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
            let home_dir = base_env
                .get("HOME")
                .or_else(|| base_env.get("USERPROFILE"))
                .map(std::path::PathBuf::from);
            let extra_dirs = extra_bin_dirs_for_os(host_os, home_dir.as_deref(), &base_env);
            let install_env = augment_install_env(&base_env, host_os, &extra_dirs);

            let log_buf = Arc::new(std::sync::Mutex::new(TailLogBuffer::new(
                DEFAULT_MAX_LOG_BYTES,
            )));
            let log_buf_cb = Arc::clone(&log_buf);
            let tx_cb = tx.clone();
            let agent_name = agent_for_thread.display_name().to_string();
            let method_cb = method_for_thread.clone();

            let result = run_install_spec(
                &exec_spec,
                host_os,
                &install_env,
                DEFAULT_INSTALL_TIMEOUT,
                move |line| {
                    let snapshot = {
                        let Ok(mut guard) = log_buf_cb.lock() else {
                            return;
                        };
                        guard.append_line(line);
                        guard.as_string()
                    };
                    let _ = tx_cb.send(InstallState {
                        phase: InstallPhase::Installing,
                        method_id: Some(method_cb.clone()),
                        message: Some(format!("Installing {agent_name} ({label})...")),
                        log: snapshot,
                        started_at_ms: Some(started_at_ms),
                        finished_at_ms: None,
                    });
                },
            );

            let final_log = log_buf.lock().map(|g| g.as_string()).unwrap_or_default();
            let finished_at_ms = current_time_ms();
            let final_state = match result {
                Ok(()) => InstallState {
                    phase: InstallPhase::Success,
                    method_id: Some(method_for_thread),
                    message: Some(format!(
                        "Installed {} successfully.",
                        agent_for_thread.display_name()
                    )),
                    log: final_log,
                    started_at_ms: Some(started_at_ms),
                    finished_at_ms: Some(finished_at_ms),
                },
                Err(err) => {
                    let log = if final_log.trim().is_empty() {
                        err.to_string()
                    } else {
                        final_log
                    };
                    InstallState {
                        phase: InstallPhase::Error,
                        method_id: Some(method_for_thread),
                        message: Some(format!(
                            "Failed to install {}: {err}",
                            agent_for_thread.display_name()
                        )),
                        log,
                        started_at_ms: Some(started_at_ms),
                        finished_at_ms: Some(finished_at_ms),
                    }
                }
            };
            let _ = tx.send(final_state);
        });

        let agent_for_ui = agent;
        cx.spawn(async move |this, cx| {
            loop {
                let mut latest: Option<InstallState> = None;
                let mut disconnected = false;
                loop {
                    match rx.try_recv() {
                        Ok(st) => latest = Some(st),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }

                if let Some(st) = latest {
                    let finished_phase = st.phase;
                    let is_done =
                        matches!(finished_phase, InstallPhase::Success | InstallPhase::Error);
                    let agent_clone = agent_for_ui.clone();
                    let _ = this.update(cx, |view, cx| {
                        view.state.apply_install_state(&agent_clone, st);
                        if finished_phase == InstallPhase::Success {
                            view.handle_refresh_models_for_agent(agent_clone.clone(), cx);
                            if agent_desk_core::coding_agent_quota::agent_supports_quota(
                                &agent_clone,
                            ) && view.state.is_agent_enabled(&agent_clone)
                            {
                                view.handle_refresh_coding_agent_quotas(
                                    Some(agent_clone.clone()),
                                    cx,
                                );
                            }
                        }
                        cx.notify();
                    });
                    if is_done {
                        break;
                    }
                }

                if disconnected {
                    break;
                }

                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
            }
        })
        .detach();
    }

    pub(crate) fn handle_set_default_agent(&mut self, agent: AgentType, cx: &mut Context<Self>) {
        let mut next = self.state.coding_agent_settings.clone();
        if let Err(err) = next.set_default_agent(agent) {
            self.state.remote_access.agent_settings_error = Some(err.to_string());
            cx.notify();
            return;
        }
        self.persist_and_sync_coding_agent_settings(next, cx);
    }

    pub(crate) fn handle_toggle_agent_enabled(
        &mut self,
        agent: AgentType,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let mut next = self.state.coding_agent_settings.clone();
        let active = self.state.active_session_count_for_agent(&agent);
        if let Err(err) = next.set_agent_enabled(agent, enabled, active) {
            self.state.remote_access.agent_settings_error = Some(err.to_string());
            cx.notify();
            return;
        }
        self.persist_and_sync_coding_agent_settings(next, cx);
    }

    pub(crate) fn handle_set_agent_default_model(
        &mut self,
        agent: AgentType,
        model_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut next = self.state.coding_agent_settings.clone();
        if let Err(err) = next.set_default_model(&agent, model_id.as_deref()) {
            self.state.remote_access.agent_settings_error = Some(err.to_string());
            cx.notify();
            return;
        }
        self.state.remote_access.open_agent_model_picker = None;
        self.persist_and_sync_coding_agent_settings(next, cx);
    }

    fn handle_select_model(
        &mut self,
        model_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.set_model_for_active(model_id);
        self.clear_model_search_input(cx);
        let focus_handle = self.composer.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    pub(crate) fn handle_toggle_skill_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.composer_eligibility().is_editable() {
            return;
        }
        self.menu_nav_index = None;
        self.state.toggle_skill_picker();
        if self.state.skill_picker_open {
            window.focus(&self.focus_handle);
        }
        cx.notify();
    }

    pub(crate) fn handle_select_skill(
        &mut self,
        skill_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composer.update(cx, |composer, cx| {
            composer.insert_skill_command(&skill_name, cx);
        });
        self.apply_skill_model_binding_on_select(&skill_name, cx);
        self.menu_nav_index = None;
        self.state.close_composer_pickers();
        let focus_handle = self.composer.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    pub(crate) fn clear_wf_attach_search_input(&mut self, cx: &mut Context<Self>) {
        self.state.workflows.attach_popover_search_query.clear();
        if !self.wf_attach_search_input.read(cx).content().is_empty() {
            self.wf_attach_search_input.update(cx, |input, cx| {
                input.restore_text(String::new(), cx);
            });
        }
    }

    pub(crate) fn handle_wf_attach_picker_navigate(&mut self, delta: i32, cx: &mut Context<Self>) {
        if !self.state.workflows.attach_popover_open || is_workflow_attach_disabled(&self.state) {
            return;
        }
        let actions = self.workflow_attach_popover_actions();
        let mask = vec![true; actions.len()];
        self.menu_nav_index =
            crate::menu_nav::move_selectable_index(self.menu_nav_index, &mask, delta);
        cx.notify();
    }

    pub(crate) fn handle_submit_wf_attach_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.workflows.attach_popover_open || is_workflow_attach_disabled(&self.state) {
            return;
        }
        let actions = self.workflow_attach_popover_actions();
        if let Some(idx) = self.menu_nav_index
            && let Some(action) = actions.get(idx).cloned()
        {
            self.execute_workflow_attach_popover_action(action, window, cx);
            return;
        }
        // If user pressed Enter directly in the search field with matching templates,
        // pick the first matching template (or first preset/action).
        if let Some(action) = actions
            .iter()
            .find(|a| matches!(a, crate::menu_nav::WorkflowAttachPopoverAction::Template(_)))
            .or_else(|| actions.first())
            .cloned()
        {
            self.execute_workflow_attach_popover_action(action, window, cx);
        }
    }

    pub(crate) fn handle_close_composer_pickers(&mut self, cx: &mut Context<Self>) {
        self.composer_plus_menu_open = false;
        self.composer_thread_menu_open = false;
        self.composer_draft_project_menu_open = false;
        self.menu_nav_index = None;
        self.model_picker_nav_index = None;
        self.state.close_composer_pickers();
        self.clear_model_search_input(cx);
        self.clear_wf_attach_search_input(cx);
        cx.notify();
    }

    pub(crate) fn handle_toggle_workflow_attach_popover(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if is_workflow_attach_disabled(&self.state) {
            return;
        }
        self.composer_plus_menu_open = false;
        self.composer_thread_menu_open = false;
        self.composer_draft_project_menu_open = false;
        self.menu_nav_index = None;
        // Go parity (`SessionChatPane.tsx` onSelectWorkflow): when a workflow is already
        // attached, clicking "Chain steps / Workflow" jumps straight to the step editor modal.
        if self.state.workflows.attach.is_some() {
            self.state.workflows.attach_popover_open = false;
            self.clear_wf_attach_search_input(cx);
            self.open_workflow_attach_modal(window, cx);
            return;
        }
        self.state.toggle_workflow_attach_popover();
        self.clear_wf_attach_search_input(cx);
        if self.state.workflows.attach_popover_open {
            let (proj, ws) = active_attach_project_context(&self.state);
            let scoped =
                filter_workflow_templates_for_project(&self.state.workflows.templates, proj, ws);
            if scoped.len() >= WORKFLOW_ATTACH_SEARCH_MIN_TEMPLATES {
                let handle = self.wf_attach_search_input.read(cx).focus_handle().clone();
                window.focus(&handle);
            } else {
                window.focus(&self.focus_handle);
            }
        }
        cx.notify();
    }

    fn handle_cancel_active_turn(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.state.selected_session_id.clone() else {
            return;
        };
        if let Some(handle) = self.server_handle.clone() {
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { handle.stop_session(&session_id) })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if let Err(err) = result {
                        view.state.load_error = Some(err);
                    } else if let Some(srv) = &view.server_handle {
                        merge_stopped_subagents_into_state(
                            &mut view.state,
                            Some(srv.active_stopped_subagents()),
                        );
                        view.state
                            .apply_subagent_overlays_to_snapshot(now_epoch_ms());
                        view.sync_inbox_list(false);
                    }
                    view.sync_subagent_polling(cx);
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        if let Err(err) = self.acp.cancel_session(&session_id) {
            self.state.load_error = Some(err.to_string());
            cx.notify();
        }
    }

    pub(crate) fn handle_open_subagent(
        &mut self,
        parent_session_id: String,
        subagent_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush_wizard_input_to_draft(cx);
        let prev_session_id = self.state.selected_session_id.clone();
        self.state
            .open_subagent(parent_session_id.clone(), subagent_id.clone());
        // Set loading AFTER open_subagent because open_subagent calls select_session -> close_subagent().
        self.state.subagent_loading = Some(subagent_id.clone());
        self.state.active_header_popover = ActiveHeaderPopover::None;
        self.state.inline_rename = None;
        self.subagent_error_is_stop_warning = false;
        self.subagent_error_from_stop = false;
        if prev_session_id.as_deref() != Some(parent_session_id.as_str()) {
            self.ensure_active_session_messages();
        }
        self.sync_inbox_list(false);
        self.sync_chat_list_reset();
        self.sync_composer_state(cx);
        self.sync_wizard_input_to_active_step(cx);
        self.handle_voice_target_changed(cx);
        window.focus(&self.focus_handle);
        self.request_subagent_messages_load(parent_session_id, subagent_id, true, cx);
        self.sync_subagent_polling(cx);
        cx.notify();
    }

    pub(crate) fn handle_close_subagent(&mut self, cx: &mut Context<Self>) {
        self.subagent_load_generation = self.subagent_load_generation.saturating_add(1);
        self.subagent_load_in_flight = false;
        self.subagent_error_is_stop_warning = false;
        self.subagent_error_from_stop = false;
        self.state.close_subagent();
        self.ensure_active_session_messages();
        self.sync_chat_list_reset();
        self.sync_composer_state(cx);
        self.sync_wizard_input_to_active_step(cx);
        self.handle_voice_target_changed(cx);
        self.sync_subagent_polling(cx);
        cx.notify();
    }

    pub(crate) fn request_subagent_messages_load(
        &mut self,
        parent_session_id: String,
        subagent_id: String,
        show_loading: bool,
        cx: &mut Context<Self>,
    ) {
        let parent_session = self
            .state
            .snapshot
            .sessions
            .iter()
            .find(|sess| sess.id == parent_session_id)
            .or_else(|| self.state.synthetic_sessions.get(&parent_session_id))
            .cloned();
        let Some(parent_session) = parent_session else {
            self.state.subagent_loading = None;
            self.state.subagent_error = Some("Không tìm thấy phiên cha.".to_string());
            self.subagent_error_is_stop_warning = false;
            self.subagent_error_from_stop = false;
            cx.notify();
            return;
        };

        self.subagent_load_generation = self.subagent_load_generation.saturating_add(1);
        let generation = self.subagent_load_generation;
        self.subagent_load_in_flight = true;
        if show_loading || !self.state.subagent_messages.contains_key(&subagent_id) {
            self.state.subagent_loading = Some(subagent_id.clone());
        }
        if show_loading {
            self.state.subagent_error = None;
            self.subagent_error_is_stop_warning = false;
            self.subagent_error_from_stop = false;
        }

        let paths = self.paths.clone();
        let sub_id_bg = subagent_id.clone();
        let now_ms = now_epoch_ms();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    load_subagent_messages_for_parent(&paths, &parent_session, &sub_id_bg, now_ms)
                        .map_err(|err| err.to_string())
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.subagent_load_generation != generation {
                    return;
                }
                view.subagent_load_in_flight = false;
                if !matches!(
                    &view.state.chat_view_mode,
                    ChatViewMode::Subagent {
                        parent_session_id: pid,
                        subagent_id: sid,
                    } if *pid == parent_session_id && *sid == subagent_id
                ) {
                    return;
                }

                match result {
                    Ok(Some((sub_info, messages))) => {
                        let prev_chat_rows = view.chat_rows.clone();
                        let prev_msgs = view.state.subagent_messages.get(&subagent_id).cloned();
                        let reconciled_sub = reconcile_subagent_info_with_live_state(
                            &view.state,
                            sub_info,
                            now_epoch_ms(),
                        );
                        view.subagent_info_cache
                            .insert(reconciled_sub.id.clone(), reconciled_sub);
                        view.state
                            .set_subagent_messages(subagent_id.clone(), messages);
                        if show_loading || !view.subagent_error_from_stop {
                            view.state.subagent_error = None;
                            view.subagent_error_is_stop_warning = false;
                            view.subagent_error_from_stop = false;
                        }
                        let next_chat_rows = view.state.build_chat_rows();
                        if show_loading
                            || prev_chat_rows != next_chat_rows
                            || prev_msgs.as_deref()
                                != view
                                    .state
                                    .subagent_messages
                                    .get(&subagent_id)
                                    .map(Vec::as_slice)
                        {
                            view.chat_rows = next_chat_rows;
                            view.chat_list.reset(view.chat_rows.len());
                        }
                    }
                    Ok(None) => {
                        if view.state.subagent_loading.as_deref() == Some(subagent_id.as_str()) {
                            view.state.subagent_loading = None;
                        }
                        view.state.subagent_error = Some(
                            "Không tìm thấy subagent này hoặc không thuộc phiên đã chọn."
                                .to_string(),
                        );
                        view.subagent_error_is_stop_warning = false;
                        view.subagent_error_from_stop = false;
                    }
                    Err(err) => {
                        if view.state.subagent_loading.as_deref() == Some(subagent_id.as_str()) {
                            view.state.subagent_loading = None;
                        }
                        view.state.subagent_error =
                            Some(format!("Không thể tải tiến độ subagent: {err}"));
                        view.subagent_error_is_stop_warning = false;
                        view.subagent_error_from_stop = false;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_stop_subagent(
        &mut self,
        parent_session_id: String,
        subagent_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.state.subagent_stopping_ids.contains(&subagent_id) {
            return;
        }
        let now_ms = now_epoch_ms();
        let (pre_stop_subagent, removed_perms) = begin_stop_subagent_attempt(
            &mut self.state,
            &mut self.subagent_info_cache,
            &mut self.subagent_error_is_stop_warning,
            &mut self.subagent_error_from_stop,
            &subagent_id,
            now_ms,
        );
        for pid in removed_perms {
            self.expanded_perm_args.remove(&pid);
        }
        self.splice_subagent_rows_preserving_scroll(Some(&subagent_id));
        self.sync_inbox_list(false);
        self.sync_wizard_input_to_active_step(cx);
        self.sync_subagent_polling(cx);
        cx.notify();

        let parent_agent_type = self
            .state
            .snapshot
            .sessions
            .iter()
            .find(|sess| sess.id == parent_session_id)
            .or_else(|| self.state.synthetic_sessions.get(&parent_session_id))
            .map_or(AgentType::Antigravity, |sess| sess.agent_type.clone());
        let server_handle = self.server_handle.clone();
        let acp = Arc::clone(&self.acp);
        let sub_id_bg = subagent_id.clone();
        let parent_id_bg = parent_session_id.clone();

        cx.spawn(async move |this, cx| {
            let result: Result<StopSubagentOutcome, String> = cx
                .background_executor()
                .spawn(async move {
                    if let Some(handle) = server_handle {
                        handle.stop_subagent(&parent_id_bg, &sub_id_bg)
                    } else {
                        let _ = acp.cancel_session(&sub_id_bg);
                        let (ls_cancelled, warning) = if parent_agent_type == AgentType::Antigravity
                            && !sub_id_bg.starts_with("agy-")
                        {
                            match cancel_cascade_direct(&sub_id_bg) {
                                Ok(_) => (true, None),
                                Err(err) => (false, Some(err.to_string())),
                            }
                        } else {
                            (false, None)
                        };
                        Ok(StopSubagentOutcome {
                            ok: true,
                            subagent_id: sub_id_bg,
                            ls_cancelled,
                            warning,
                        })
                    }
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                let done_now = now_epoch_ms();
                apply_stop_subagent_result(
                    &mut view.state,
                    &mut view.subagent_info_cache,
                    &mut view.subagent_error_is_stop_warning,
                    &mut view.subagent_error_from_stop,
                    &subagent_id,
                    pre_stop_subagent,
                    result,
                    done_now,
                );
                view.splice_subagent_rows_preserving_scroll(Some(&subagent_id));
                view.sync_inbox_list(false);
                view.sync_subagent_polling(cx);
                view.trigger_background_reload(false, cx);
                if matches!(
                    &view.state.chat_view_mode,
                    ChatViewMode::Subagent {
                        parent_session_id: pid,
                        subagent_id: sid,
                    } if *pid == parent_session_id && *sid == subagent_id
                ) {
                    view.request_subagent_messages_load(parent_session_id, subagent_id, false, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn active_split_subagent_ids(&self) -> HashSet<String> {
        let scope = self.state.active_split_scope();
        let Some(layout) = self.state.split_workspace.layout_for_scope(&scope) else {
            return HashSet::new();
        };
        layout
            .list_leaves()
            .into_iter()
            .filter_map(|leaf| match &leaf.target {
                crate::split_layout::SplitLeafTarget::Subagent { subagent_id, .. } => {
                    let norm = normalize_subagent_id(subagent_id);
                    (!norm.is_empty()).then_some(norm)
                }
                _ => None,
            })
            .collect()
    }

    fn current_chat_messages_slice(&self) -> &[ChatMessage] {
        match &self.state.chat_view_mode {
            ChatViewMode::Subagent { subagent_id, .. } => self
                .state
                .subagent_messages
                .get(subagent_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
            _ => self
                .state
                .selected_session_id
                .as_deref()
                .and_then(|sid| self.state.messages_by_session.get(sid))
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        }
    }

    fn current_chat_subagents_slice(&self) -> &[SubagentInfo] {
        match &self.state.chat_view_mode {
            ChatViewMode::Subagent { .. } => &[],
            _ => self
                .state
                .active_session()
                .map(|sess| sess.subagents.as_slice())
                .unwrap_or(&[]),
        }
    }

    pub(crate) fn splice_subagent_rows_preserving_scroll(
        &mut self,
        target_subagent_id: Option<&str>,
    ) {
        if matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. }) {
            return;
        }
        let target_norm = target_subagent_id
            .map(normalize_subagent_id)
            .filter(|s| !s.is_empty());
        let row_matches = |row: &ChatRow, target: Option<&str>| match (row, target) {
            (ChatRow::SubagentGroup { entries }, Some(target)) => entries
                .iter()
                .any(|entry| normalize_subagent_id(&entry.id) == target),
            (ChatRow::SubagentsFallback { subagent_ids }, Some(target)) => subagent_ids
                .iter()
                .any(|id| normalize_subagent_id(id) == target),
            (ChatRow::SubagentsFallback { .. }, None) => true,
            _ => false,
        };

        let next_rows = self.state.build_chat_rows();
        if next_rows != self.chat_rows {
            let msgs = self.current_chat_messages_slice();
            let subagents = self.current_chat_subagents_slice();
            let split_subs = self.active_split_subagent_ids();
            let snap = ChatRowDiffSnap {
                msgs,
                subagents,
                stopping_ids: &self.state.subagent_stopping_ids,
                split_sub_ids: &split_subs,
            };
            if let Some((range, count)) =
                compute_chat_list_splice(&self.chat_rows, &snap, &next_rows, &snap)
            {
                let start = range.start;
                self.chat_rows = next_rows;
                self.chat_list.splice(range, count);
                for (ix, row) in self.chat_rows.iter().take(start).enumerate() {
                    if row_matches(row, target_norm.as_deref()) {
                        self.chat_list.splice(ix..ix.saturating_add(1), 1);
                    }
                }
            }
            return;
        }

        for (ix, row) in self.chat_rows.iter().enumerate() {
            if row_matches(row, target_norm.as_deref()) {
                self.chat_list.splice(ix..ix.saturating_add(1), 1);
            }
        }
    }

    pub(crate) fn toggle_idle_subagents_card(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if !self.expanded_idle_subagents_sessions.remove(session_id) {
            self.expanded_idle_subagents_sessions
                .insert(session_id.to_string());
        }
        if self.state.selected_session_id.as_deref() == Some(session_id) {
            self.splice_subagent_rows_preserving_scroll(None);
        }
        cx.notify();
    }

    pub(crate) fn toggle_finished_subagents_fold(
        &mut self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.expanded_finished_subagents_sessions.remove(session_id) {
            self.expanded_finished_subagents_sessions
                .insert(session_id.to_string());
        }
        if self.state.selected_session_id.as_deref() == Some(session_id) {
            self.splice_subagent_rows_preserving_scroll(None);
        }
        cx.notify();
    }

    fn active_wizard_step_index(&self, perm_id: &str) -> Option<usize> {
        let total = self
            .state
            .pending_permissions_for_active()
            .into_iter()
            .find(|perm| perm.id == perm_id && !perm.questions.is_empty())
            .map(|perm| perm.questions.len())?;
        let step = self
            .state
            .question_drafts
            .get(perm_id)
            .map_or(0, |draft| draft.step_index)
            .min(total.saturating_sub(1));
        Some(step)
    }

    fn sync_active_wizard_text(&mut self, text: String) -> bool {
        let Some(perm_id) = self.active_wizard_perm_id.clone() else {
            return false;
        };
        let Some(step_index) = self.active_wizard_step_index(&perm_id) else {
            return false;
        };
        let existing = self
            .state
            .question_drafts
            .get(&perm_id)
            .and_then(|draft| draft.custom_texts.get(&step_index))
            .map(String::as_str)
            .unwrap_or("");
        if existing == text {
            return false;
        }
        self.state
            .set_question_custom_text(&perm_id, step_index, text);
        true
    }

    fn handle_wizard_input_changed(
        &mut self,
        input: &Entity<ComposerView>,
        cx: &mut Context<Self>,
    ) {
        let text = input.read(cx).content().to_string();
        if self.sync_active_wizard_text(text) {
            cx.notify();
        }
    }

    pub(crate) fn flush_wizard_input_to_draft(&mut self, cx: &Context<Self>) {
        let text = self.wizard_input.read(cx).content().to_string();
        let _ = self.sync_active_wizard_text(text);
    }

    pub(crate) fn sync_wizard_input_to_active_step(&mut self, cx: &mut Context<Self>) {
        let mut target_invalidated = false;
        if let Some((synced_id, _)) = &self.synced_wizard_target
            && !self.state.pending_permissions.contains_key(synced_id)
        {
            self.synced_wizard_target = None;
            target_invalidated = true;
        }

        let question_perms: Vec<(String, usize)> = self
            .state
            .pending_permissions_for_active()
            .into_iter()
            .filter(|perm| !perm.questions.is_empty())
            .map(|perm| (perm.id.clone(), perm.questions.len()))
            .collect();

        let selected = self
            .active_wizard_perm_id
            .as_deref()
            .and_then(|id| question_perms.iter().find(|(pid, _)| pid == id))
            .or_else(|| question_perms.first())
            .cloned();

        let desired_target = selected.map(|(perm_id, total)| {
            let max_step = total.saturating_sub(1);
            if let Some(draft) = self.state.question_drafts.get_mut(&perm_id)
                && draft.step_index > max_step
            {
                draft.step_index = max_step;
            }
            let step_index = self
                .state
                .question_drafts
                .get(&perm_id)
                .map_or(0, |draft| draft.step_index)
                .min(max_step);
            (perm_id, step_index)
        });

        self.active_wizard_perm_id = desired_target.as_ref().map(|(id, _)| id.clone());
        if !target_invalidated && self.synced_wizard_target == desired_target {
            return;
        }
        self.synced_wizard_target = desired_target.clone();

        let target_text = match desired_target {
            Some((perm_id, step_index)) => self
                .state
                .question_drafts
                .get(&perm_id)
                .and_then(|draft| draft.custom_texts.get(&step_index))
                .cloned()
                .unwrap_or_default(),
            None => String::new(),
        };

        if self.wizard_input.read(cx).content() != target_text {
            self.wizard_input.update(cx, |input, cx| {
                input.restore_text(target_text, cx);
            });
        }
    }

    fn handle_select_wizard_card(
        &mut self,
        perm_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush_wizard_input_to_draft(cx);
        self.active_wizard_perm_id = Some(perm_id);
        self.sync_wizard_input_to_active_step(cx);
        let focus_handle = self.wizard_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    pub(crate) fn handle_toggle_question_option(
        &mut self,
        perm_id: &str,
        step_index: usize,
        option: &str,
        is_multi_select: bool,
        cx: &mut Context<Self>,
    ) {
        self.flush_wizard_input_to_draft(cx);
        self.state
            .toggle_question_option(perm_id, step_index, option, is_multi_select);
        if self.active_wizard_perm_id.as_deref() != Some(perm_id) {
            self.active_wizard_perm_id = Some(perm_id.to_string());
            self.sync_wizard_input_to_active_step(cx);
        }
        cx.notify();
    }

    pub(crate) fn handle_step_question(
        &mut self,
        perm_id: &str,
        delta: isize,
        total_steps: usize,
        cx: &mut Context<Self>,
    ) {
        self.flush_wizard_input_to_draft(cx);
        self.state.step_question(perm_id, delta, total_steps);
        if let Some(perm) = self.state.pending_permissions.get(perm_id).cloned()
            && let Some(draft) = self.state.question_drafts.get(perm_id)
        {
            let root_id = perm.effective_session_id().to_string();
            let project_name = self
                .state
                .snapshot
                .sessions
                .iter()
                .find(|s| s.id == root_id)
                .map(|s| s.project_name.clone())
                .unwrap_or_default();
            if let Some(planned) =
                self.state
                    .voice
                    .plan_question_step_speech(&perm, draft.step_index, &project_name)
            {
                self.dispatch_planned_voice_speech(vec![planned]);
            }
        }
        self.active_wizard_perm_id = Some(perm_id.to_string());
        self.sync_wizard_input_to_active_step(cx);
        cx.notify();
    }

    fn handle_wizard_enter(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.flush_wizard_input_to_draft(cx);
        let Some(perm_id) = self.active_wizard_perm_id.clone() else {
            return;
        };
        let Some(total) = self
            .state
            .pending_permissions_for_active()
            .into_iter()
            .find(|perm| perm.id == perm_id && !perm.questions.is_empty())
            .map(|perm| perm.questions.len())
        else {
            return;
        };
        let step_index = self
            .state
            .question_drafts
            .get(&perm_id)
            .map_or(0, |draft| draft.step_index)
            .min(total.saturating_sub(1));
        if !self.state.is_question_step_answered(&perm_id, step_index) {
            return;
        }
        if step_index.saturating_add(1) < total {
            self.handle_step_question(&perm_id, 1, total, cx);
        } else {
            self.handle_submit_question_answers(&perm_id, cx);
        }
    }

    fn send_hook_permission_decision(
        &mut self,
        perm_id: &str,
        allow: bool,
        reason: Option<String>,
        answers: Option<Vec<AskQuestionAnswer>>,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = &self.server_handle else {
            self.state.load_error =
                Some("Server nội bộ chưa sẵn sàng để phản hồi hook.".to_string());
            cx.notify();
            return;
        };
        match handle.decide_hook_permission(perm_id, allow, reason, answers) {
            Ok(()) => {
                self.state.apply_hook_permission_resolved(perm_id);
                self.expanded_perm_args.remove(perm_id);
                self.sync_inbox_list(false);
                self.sync_wizard_input_to_active_step(cx);
                self.sync_subagent_polling(cx);
                cx.notify();
            }
            Err(err) => {
                self.state.load_error = Some(err);
                cx.notify();
            }
        }
    }

    fn send_ls_permission_decision(
        &mut self,
        perm_id: &str,
        allow: bool,
        reason: Option<String>,
        answers: Option<Vec<AskQuestionAnswer>>,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self.server_handle.clone() else {
            self.state.load_error = Some(
                "Server nội bộ chưa sẵn sàng để phản hồi yêu cầu Language Server.".to_string(),
            );
            cx.notify();
            return;
        };
        if !self.deciding_ls_perm_ids.insert(perm_id.to_string()) {
            return;
        }
        let perm_id_owned = perm_id.to_string();
        let perm_id_bg = perm_id_owned.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { handle.decide_ls_permission(&perm_id_bg, allow, reason, answers) },
                )
                .await;
            let _ = this.update(cx, |view, cx| {
                view.deciding_ls_perm_ids.remove(&perm_id_owned);
                match result {
                    Ok(()) => {
                        view.state.apply_hook_permission_resolved(&perm_id_owned);
                        view.expanded_perm_args.remove(&perm_id_owned);
                        view.sync_inbox_list(false);
                        view.sync_wizard_input_to_active_step(cx);
                        view.sync_subagent_polling(cx);
                    }
                    Err(err) => {
                        view.state.load_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_submit_question_answers(&mut self, perm_id: &str, cx: &mut Context<Self>) {
        self.flush_wizard_input_to_draft(cx);
        let Some(questions) = self
            .state
            .pending_permissions
            .get(perm_id)
            .map(|perm| perm.questions.clone())
        else {
            return;
        };
        let (answers, summary) = self.state.build_question_submission(perm_id, &questions);

        if perm_id.starts_with(HOOK_PERM_ID_PREFIX) {
            let reason = (!summary.trim().is_empty()).then_some(summary);
            self.send_hook_permission_decision(perm_id, true, reason, Some(answers), cx);
            return;
        }
        if is_ls_permission_id(perm_id) {
            let reason = (!summary.trim().is_empty()).then_some(summary);
            self.send_ls_permission_decision(perm_id, true, reason, Some(answers), cx);
            return;
        }

        if let Err(err) = self.acp.decide_permission(perm_id, true) {
            self.state.load_error = Some(err.to_string());
            cx.notify();
        }
    }

    pub(crate) fn handle_permission_decision(
        &mut self,
        perm_id: &str,
        allow: bool,
        cx: &mut Context<Self>,
    ) {
        if perm_id.starts_with(HOOK_PERM_ID_PREFIX) {
            self.send_hook_permission_decision(perm_id, allow, None, None, cx);
            return;
        }
        if is_ls_permission_id(perm_id) {
            self.send_ls_permission_decision(perm_id, allow, None, None, cx);
            return;
        }

        if let Err(err) = self.acp.decide_permission(perm_id, allow) {
            self.state.load_error = Some(err.to_string());
            cx.notify();
        }
    }

    fn handle_toggle_permission_args(&mut self, perm_id: &str, cx: &mut Context<Self>) {
        if !self.expanded_perm_args.remove(perm_id) {
            self.expanded_perm_args.insert(perm_id.to_string());
        }
        cx.notify();
    }

    pub(crate) fn maybe_auto_load_more_messages(&mut self, cx: &mut Context<Self>) {
        let has_more = matches!(
            self.chat_rows.first(),
            Some(ChatRow::LoadMore { hidden_older }) if *hidden_older > 0
        );
        let max_scroll_y = f32::from(self.chat_list.max_offset_for_scrollbar().height);
        let scroll_y = -f32::from(self.chat_list.scroll_px_offset_for_scrollbar().y);
        if !crate::chat_view::should_auto_load_older_messages(
            has_more,
            self.chat_load_more_in_flight,
            max_scroll_y,
            scroll_y,
            crate::chat_view::LOAD_MORE_SCROLL_THRESHOLD_PX,
        ) {
            return;
        }
        self.chat_load_more_in_flight = true;
        self.chat_load_more_gen = self.chat_load_more_gen.saturating_add(1);
        let load_gen = self.chat_load_more_gen;
        if !self.chat_rows.is_empty() {
            self.chat_list.splice(0..1, 1);
        }
        cx.notify();

        let timer = cx.background_executor().timer(Duration::from_millis(90));
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| {
                if this.chat_load_more_gen != load_gen {
                    return;
                }
                this.chat_load_more_in_flight = false;
                this.handle_load_more_messages(cx);
            });
        })
        .detach();
    }

    pub(crate) fn handle_load_more_messages(&mut self, cx: &mut Context<Self>) {
        self.chat_load_more_in_flight = false;
        self.chat_load_more_gen = self.chat_load_more_gen.saturating_add(1);
        let old_rows = std::mem::take(&mut self.chat_rows);
        let old_len = old_rows.len();
        self.state.load_more_messages();
        let next_rows = self.state.build_chat_rows();
        let new_len = next_rows.len();
        let anchor_ix = new_len.saturating_sub(old_len.saturating_sub(1));
        let tail_aligned =
            old_len > 1 && new_len > old_len && old_rows.get(1) == next_rows.get(anchor_ix);
        let prev_scroll_top = self.chat_list.logical_scroll_top();
        self.chat_rows = next_rows;
        if tail_aligned && let Some((range, count)) = chat_load_more_splice(old_len, new_len) {
            self.chat_list.splice(range, count);
            if prev_scroll_top.item_ix == 0 {
                self.chat_list.scroll_to(gpui::ListOffset {
                    item_ix: anchor_ix,
                    offset_in_item: prev_scroll_top.offset_in_item,
                });
            }
        } else {
            self.chat_list.reset(new_len);
        }
        cx.notify();
    }

    pub(crate) fn handle_toggle_thinking(
        &mut self,
        row_ix: usize,
        msg_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.state.toggle_thinking(msg_id);
        if row_ix < self.chat_rows.len() {
            self.chat_list.splice(row_ix..row_ix + 1, 1);
        }
        cx.notify();
    }

    pub(crate) fn handle_toggle_tool(
        &mut self,
        row_ix: usize,
        msg_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.state.toggle_tool(msg_id);
        if row_ix < self.chat_rows.len() {
            self.chat_list.splice(row_ix..row_ix + 1, 1);
        }
        cx.notify();
    }

    pub(crate) fn handle_toggle_tool_group(
        &mut self,
        row_ix: usize,
        group_key: &str,
        cx: &mut Context<Self>,
    ) {
        self.state.toggle_tool_group(group_key);
        if row_ix < self.chat_rows.len() {
            self.chat_list.splice(row_ix..row_ix + 1, 1);
        }
        cx.notify();
    }

    pub(crate) fn handle_toggle_streaming_thinking(
        &mut self,
        session_id: String,
        block_id: String,
        is_last_block: bool,
        cx: &mut Context<Self>,
    ) {
        self.state
            .toggle_streaming_thinking(&session_id, &block_id, is_last_block);
        self.flush_streaming_tail_now(cx);
    }

    pub(crate) fn handle_toggle_streaming_tool_group(
        &mut self,
        session_id: String,
        block_id: String,
        cx: &mut Context<Self>,
    ) {
        self.state
            .toggle_streaming_tool_group(&session_id, &block_id);
        self.flush_streaming_tail_now(cx);
    }

    pub(crate) fn handle_toggle_streaming_tool_step(
        &mut self,
        session_id: String,
        call_id: String,
        cx: &mut Context<Self>,
    ) {
        self.state.toggle_streaming_tool_step(&session_id, &call_id);
        self.flush_streaming_tail_now(cx);
    }

    pub(crate) fn handle_toggle_all_thinking(&mut self, cx: &mut Context<Self>) {
        self.state.toggle_all_thinking();
        let count = self.chat_rows.len();
        if count > 0 {
            self.chat_list.splice(0..count, count);
        }
        cx.notify();
    }

    pub(crate) fn update_selection_and_notify(
        &mut self,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut WorkspaceState),
    ) {
        self.flush_wizard_input_to_draft(cx);
        let prev_session_id = self.state.selected_session_id.clone();
        let was_draft = self.state.new_session_draft.is_some();
        let was_subagent = matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. });
        update(&mut self.state);
        if was_subagent && !matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. }) {
            self.subagent_error_is_stop_warning = false;
            self.subagent_error_from_stop = false;
        }
        self.ensure_active_session_messages();
        self.state.sync_split_layout_with_selection(now_epoch_ms());
        self.ensure_visible_split_sessions_loaded();
        self.sync_secondary_pane_scrolls();
        self.sync_inbox_list(false);
        self.handle_voice_target_changed(cx);
        if self.state.selected_session_id != prev_session_id
            || was_draft != self.state.new_session_draft.is_some()
            || was_subagent != matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. })
            || self.state.build_chat_rows().len() != self.chat_rows.len()
        {
            if self.state.selected_session_id != prev_session_id
                && self.markdown_panel.is_open()
                && self.markdown_panel.session_id != self.state.selected_session_id
            {
                self.markdown_panel.close();
            }
            self.sync_chat_list_reset();
        }
        if should_load_diff_summary_for_mode(
            &self.state.chat_view_mode,
            self.state.new_session_draft.is_some(),
        ) {
            let selection_changed = self.state.selected_session_id != prev_session_id
                || was_draft != self.state.new_session_draft.is_some();
            if self.state.chat_view_mode == ChatViewMode::Diff {
                self.sync_diff_list(selection_changed);
            }
            if let Some(active_id) = self.state.selected_session_id.clone() {
                self.request_diff_summary_load(active_id, false, cx);
            }
        }
        self.sync_composer_state(cx);
        self.sync_wizard_input_to_active_step(cx);
        self.sync_workflow_checkpoint_note_input(cx);
        self.sync_subagent_polling(cx);
        if self.state.selected_session_id != prev_session_id {
            self.persist_split_layouts();
        }
        cx.notify();
    }

    pub(crate) fn render_draft_empty_state(&self, draft: &NewSessionDraft) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let subtitle = new_session_header_subtitle(draft);
        let Some(branch) = draft.branch_source.as_ref() else {
            return div().flex_1().min_h(px(0.0));
        };

        let card = div()
            .w_full()
            .max_w(px(560.0))
            .p(px(20.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child("Branch new conversation"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                    .child(format!("Workspace: {subtitle}")),
            )
            .child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0x06b6d4, 0.267, p))
                    .bg(crate::theme::status_tint_for_hex(0x06b6d4, 0.078, p))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xa5f3fc, p))
                    .child(format!(
                        "Branched from \"{}\" (step #{}, {} messages) — {}",
                        branch.session_title,
                        branch.step_index,
                        branch.snapshot_count,
                        branch.preview_snippet
                    )),
            );
        div()
            .flex_1()
            .min_h(px(0.0))
            .p(px(20.0))
            .flex()
            .flex_col()
            .justify_center()
            .items_center()
            .child(card)
    }

    pub(crate) fn render_header_popover(
        &self,
        sess: &Session,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let popover_kind = self.state.active_header_popover;
        let menu_size = match popover_kind {
            ActiveHeaderPopover::None => return None,
            ActiveHeaderPopover::Lifecycle => (216.0, 210.0),
            ActiveHeaderPopover::Labels => (270.0, 320.0),
            ActiveHeaderPopover::Group => (270.0, 320.0),
            ActiveHeaderPopover::SessionMenu => (260.0, 380.0),
        };
        let card: Div = match popover_kind {
            ActiveHeaderPopover::None => return None,
            ActiveHeaderPopover::SessionMenu => {
                use crate::icons::IconName;
                use crate::ui_kit::{menu_divider, menu_item_row};

                let is_pinned = sess.pinned_at_ms.is_some();
                let pin_sid = sess.id.clone();
                let existing_pin = sess.pinned_at_ms;

                let session_direct = self
                    .state
                    .auto_approve
                    .sessions
                    .iter()
                    .any(|(k, &v)| v && k.trim() == sess.id.trim());
                let session_project =
                    (!sess.project_name.trim().is_empty()).then_some(sess.project_name.as_str());
                let auto_source = self
                    .state
                    .effective_auto_approve_source(&sess.id, session_project);
                let aa_label = if self.auto_approve_pending {
                    "Auto-Approve: Updating..."
                } else {
                    session_auto_approve_badge(session_direct, auto_source)
                };
                let aa_sid = sess.id.clone();

                let is_child = !sess.parent_session_id.trim().is_empty();
                let can_create_sub = sess.agent_type == AgentType::Antigravity
                    && (!sess.workspace_path.trim().is_empty()
                        || agent_desk_core::metadata::resolve_root_session_id(
                            &self.state.snapshot.sessions,
                            &sess.id,
                        )
                        .and_then(|rid| {
                            self.state
                                .snapshot
                                .sessions
                                .iter()
                                .find(|candidate| candidate.id == rid)
                        })
                        .is_some_and(|root| !root.workspace_path.trim().is_empty()));

                let hdr_hi = self.menu_nav_index;
                let mut hdr_idx = 0usize;
                let mut next_hdr_hi = || {
                    let ix = hdr_idx;
                    hdr_idx = hdr_idx.saturating_add(1);
                    hdr_hi == Some(ix)
                };
                let pin_hi = next_hdr_hi();
                let auto_approve_hi = next_hdr_hi() && !self.auto_approve_pending;
                let thinking_hi = next_hdr_hi();

                let mut menu = div()
                    .w(px(260.0))
                    .p(px(5.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(p.menu_border)
                    .bg(p.menu_bg)
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "hdr-menu-pin",
                                Some(IconName::Pin),
                                if is_pinned {
                                    "Unpin session"
                                } else {
                                    "Pin session"
                                },
                                false,
                                is_pinned,
                                false,
                                p,
                            )
                            .child(crate::ui_kit::kbd_chip("p", p)),
                            pin_hi,
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.menu_nav_index = None;
                                this.state.close_header_popover();
                                this.mutate_session_pin(
                                    pin_sid.clone(),
                                    !is_pinned,
                                    existing_pin,
                                    false,
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "hdr-menu-auto-approve",
                                Some(IconName::ShieldCheck),
                                aa_label,
                                false,
                                session_direct,
                                false,
                                p,
                            )
                            .child(crate::ui_kit::kbd_chip("a", p)),
                            auto_approve_hi,
                            p,
                        )
                        .when(!self.auto_approve_pending, |row| {
                            row.on_click(cx.listener(move |this, _event, _window, cx| {
                                this.menu_nav_index = None;
                                this.state.close_header_popover();
                                this.toggle_auto_approve(
                                    AutoApproveScope::Session,
                                    Some(aa_sid.clone()),
                                    !session_direct,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "hdr-menu-thinking",
                                Some(IconName::Eye),
                                if self.state.show_all_thinking {
                                    "Collapse thinking blocks"
                                } else {
                                    "Expand thinking blocks"
                                },
                                false,
                                self.state.show_all_thinking,
                                false,
                                p,
                            )
                            .child(crate::ui_kit::kbd_chip("t", p)),
                            thinking_hi,
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.menu_nav_index = None;
                                this.state.close_header_popover();
                                this.handle_toggle_all_thinking(cx);
                            },
                        )),
                    )
                    .child(menu_divider(p));

                if !is_child {
                    let group_label = (!sess.group_id.trim().is_empty())
                        .then(|| self.groups_by_id.get(sess.group_id.trim()))
                        .flatten()
                        .map(|grp| format!("Group: {}", truncate_chars(&grp.name, 16)))
                        .unwrap_or_else(|| "Group...".to_string());
                    menu = menu.child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "hdr-menu-group",
                                Some(IconName::Layers),
                                group_label,
                                false,
                                false,
                                false,
                                p,
                            )
                            .child(crate::ui_kit::kbd_chip("g", p)),
                            next_hdr_hi(),
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.menu_nav_index = None;
                                this.state.active_header_popover = ActiveHeaderPopover::Group;
                                cx.notify();
                            },
                        )),
                    );
                }

                if can_create_sub {
                    let sub_sid = sess.id.clone();
                    menu = menu.child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "hdr-menu-sub-session",
                                Some(IconName::GitBranchPlus),
                                "New sub-session",
                                false,
                                false,
                                false,
                                p,
                            )
                            .child(crate::ui_kit::kbd_chip("n", p)),
                            next_hdr_hi(),
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.menu_nav_index = None;
                                this.state.close_header_popover();
                                this.handle_begin_sub_session_draft(sub_sid.clone(), window, cx);
                            },
                        )),
                    );
                }

                if is_child {
                    let jump_pid = sess.parent_session_id.trim().to_string();
                    let detach_cid = sess.id.clone();
                    menu = menu
                        .child(
                            crate::ui_kit::with_menu_focus_highlight(
                                menu_item_row(
                                    "hdr-menu-open-parent",
                                    Some(IconName::ArrowLeft),
                                    "Open parent session",
                                    false,
                                    false,
                                    false,
                                    p,
                                )
                                .child(crate::ui_kit::kbd_chip("o", p)),
                                next_hdr_hi(),
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    let target_pid = jump_pid.clone();
                                    this.menu_nav_index = None;
                                    this.state.close_header_popover();
                                    this.update_selection_and_notify(cx, move |state| {
                                        state.select_session_from_spotlight(&target_pid);
                                    });
                                },
                            )),
                        )
                        .child(
                            crate::ui_kit::with_menu_focus_highlight(
                                menu_item_row(
                                    "hdr-menu-detach-parent",
                                    Some(IconName::Link),
                                    "Detach from parent",
                                    false,
                                    false,
                                    false,
                                    p,
                                )
                                .child(crate::ui_kit::kbd_chip("u", p)),
                                next_hdr_hi(),
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    this.menu_nav_index = None;
                                    this.state.close_header_popover();
                                    this.mutate_session_parent(
                                        detach_cid.clone(),
                                        None,
                                        false,
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        );
                } else if self.state.can_attach_parent(&sess.id) {
                    let attach_sid = sess.id.clone();
                    menu = menu.child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "hdr-menu-attach-parent",
                                Some(IconName::Link),
                                "Attach parent...",
                                false,
                                false,
                                false,
                                p,
                            )
                            .child(crate::ui_kit::kbd_chip("l", p)),
                            next_hdr_hi(),
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.menu_nav_index = None;
                                this.state.close_header_popover();
                                this.open_attach_parent_modal(attach_sid.clone(), window, cx);
                            },
                        )),
                    );
                }

                let voice_on = self.state.voice.settings.enabled;
                menu = menu
                    .child(menu_divider(p))
                    .child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "hdr-menu-voice-toggle",
                                Some(IconName::Bell),
                                if voice_on {
                                    "Voice announcements (on)"
                                } else {
                                    "Voice announcements"
                                },
                                false,
                                voice_on,
                                false,
                                p,
                            )
                            .child(crate::ui_kit::kbd_chip("v", p)),
                            next_hdr_hi(),
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.menu_nav_index = None;
                                this.state.close_header_popover();
                                this.handle_toggle_voice_enabled(cx);
                            },
                        )),
                    )
                    .child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "hdr-menu-voice-settings",
                                Some(IconName::Settings),
                                "Voice settings...",
                                false,
                                false,
                                false,
                                p,
                            )
                            .child(crate::ui_kit::kbd_chip("s", p)),
                            next_hdr_hi(),
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                this.menu_nav_index = None;
                                this.state.close_header_popover();
                                this.open_voice_settings_modal(window, cx);
                            },
                        )),
                    );

                if !sess.workspace_path.trim().is_empty() {
                    let ws_for_ed = sess.workspace_path.clone();
                    let ws_for_fd = sess.workspace_path.clone();
                    menu = menu.child(menu_divider(p));
                    if !self.state.editors.editors.is_empty() {
                        menu = menu.child(
                            crate::ui_kit::with_menu_focus_highlight(
                                menu_item_row(
                                    "hdr-menu-open-editor",
                                    Some(IconName::Code),
                                    "Open with editor",
                                    false,
                                    false,
                                    false,
                                    p,
                                )
                                .child(crate::ui_kit::kbd_chip("e", p)),
                                next_hdr_hi(),
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    this.menu_nav_index = None;
                                    this.state.close_header_popover();
                                    this.handle_open_project_in_editor(ws_for_ed.clone(), None, cx);
                                },
                            )),
                        );
                    }
                    menu = menu.child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "hdr-menu-open-finder",
                                Some(IconName::FolderOpen),
                                "Open in Finder",
                                false,
                                false,
                                false,
                                p,
                            )
                            .child(crate::ui_kit::kbd_chip("f", p)),
                            next_hdr_hi(),
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.menu_nav_index = None;
                                this.state.close_header_popover();
                                this.handle_open_folder(ws_for_fd.clone(), cx);
                            },
                        )),
                    );
                }

                let move_sid = sess.id.clone();
                let delete_sid = sess.id.clone();
                menu.child(menu_divider(p))
                    .child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "hdr-menu-move-project",
                                Some(IconName::Folder),
                                "Move to project...",
                                false,
                                false,
                                false,
                                p,
                            )
                            .child(crate::ui_kit::kbd_chip("m", p)),
                            next_hdr_hi(),
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.menu_nav_index = None;
                                this.state.close_header_popover();
                                this.open_move_project_modal(move_sid.clone(), window, cx);
                            },
                        )),
                    )
                    .child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "hdr-menu-delete-session",
                                Some(IconName::Trash),
                                "Delete session...",
                                true,
                                false,
                                false,
                                p,
                            )
                            .child(crate::ui_kit::kbd_chip("d", p)),
                            next_hdr_hi(),
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.menu_nav_index = None;
                                this.state.close_header_popover();
                                this.open_delete_session_modal(delete_sid.clone(), window, cx);
                            },
                        )),
                    )
            }
            ActiveHeaderPopover::Group => {
                let project_groups = self.state.groups_for_session(sess);
                let resolved_project_id =
                    self.state.resolve_project_id_for_name(&sess.project_name);
                let current_gid = sess.group_id.trim();

                let mut list_box = div()
                    .id("group-popover-scroll")
                    .w_full()
                    .max_h(px(220.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&self.group_popover_scroll)
                    .flex()
                    .flex_col()
                    .gap(px(4.0));

                let grp_hi = self.menu_nav_index;
                let group_count = project_groups.len();
                let none_selected = current_gid.is_empty();
                let clear_sid = sess.id.clone();
                list_box = list_box.child(crate::ui_kit::with_menu_focus_highlight(
                    div()
                        .id("header-group-none-opt")
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(if none_selected {
                            crate::theme::status_tint_for_hex(0x3b82f6, 0.502, p)
                        } else {
                            p.border_hairline
                        })
                        .bg(if none_selected {
                            crate::theme::status_tint_for_hex(0x2563eb, 0.200, p)
                        } else {
                            p.bg_raised
                        })
                        .hover(move |style| {
                            style.bg(if none_selected {
                                crate::theme::status_tint_for_hex(0x2563eb, 0.267, p)
                            } else {
                                p.bg_hover
                            })
                        })
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .text_xs()
                        .text_color(if none_selected {
                            p.text_primary
                        } else {
                            p.text_secondary
                        })
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.menu_nav_index = None;
                            if none_selected {
                                this.state.close_header_popover();
                                cx.notify();
                            } else {
                                this.mutate_session_group(clear_sid.clone(), None, window, cx);
                            }
                        }))
                        .child("No group")
                        .when(none_selected, |el| {
                            el.child(
                                div()
                                    .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                                    .child("✓"),
                            )
                        }),
                    grp_hi == Some(0),
                    p,
                ));

                if project_groups.is_empty() {
                    list_box = list_box.child(
                        div()
                            .px(px(8.0))
                            .py(px(6.0))
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("No groups in this project yet."),
                    );
                } else {
                    for (idx, grp) in project_groups.into_iter().enumerate() {
                        let is_assigned = current_gid == grp.id.as_str();
                        let sid = sess.id.clone();
                        let gid = grp.id.clone();

                        list_box = list_box.child(crate::ui_kit::with_menu_focus_highlight(
                            div()
                                .id(("header-group-opt", idx))
                                .w_full()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(if is_assigned {
                                    crate::theme::status_tint_for_hex(0x06b6d4, 0.502, p)
                                } else {
                                    p.border_hairline
                                })
                                .bg(if is_assigned {
                                    crate::theme::status_tint_for_hex(0x06b6d4, 0.141, p)
                                } else {
                                    p.bg_raised
                                })
                                .hover(move |style| {
                                    style.bg(if is_assigned {
                                        crate::theme::status_tint_for_hex(0x06b6d4, 0.200, p)
                                    } else {
                                        p.bg_hover
                                    })
                                })
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    this.menu_nav_index = None;
                                    if is_assigned {
                                        this.state.close_header_popover();
                                        cx.notify();
                                    } else {
                                        this.mutate_session_group(
                                            sid.clone(),
                                            Some(gid.clone()),
                                            window,
                                            cx,
                                        );
                                    }
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .child(
                                            div()
                                                .w(px(7.0))
                                                .h(px(7.0))
                                                .rounded_full()
                                                .flex_shrink_0()
                                                .bg(p.diff_renamed_ink),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .text_color(p.text_secondary)
                                                .child(grp.name.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if is_assigned {
                                            crate::theme::status_ink_for_hex(0x67e8f9, p)
                                        } else {
                                            p.text_muted
                                        })
                                        .child(if is_assigned { "✓" } else { " " }),
                                ),
                            grp_hi == Some(idx + 1),
                            p,
                        ));
                    }
                }

                let mut card = div()
                    .w(px(270.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.bg_card)
                    .p(px(10.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_secondary)
                                    .child("Session group"),
                            )
                            .child(
                                div()
                                    .id("header-group-close-btn")
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .hover(|style| style.bg(p.bg_hover))
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.state.close_header_popover();
                                        cx.notify();
                                    }))
                                    .child("✕"),
                            ),
                    );

                if let Some(err) = self.state.metadata_error.as_deref() {
                    card = card.child(metadata_error_banner(err, p));
                }

                card = card.child(list_box);
                if let Some(pid) = resolved_project_id {
                    card = card.child(crate::ui_kit::with_menu_focus_highlight(
                        div()
                            .id("header-group-manage-btn")
                            .pt(px(6.0))
                            .border_t_1()
                            .border_color(p.border_hairline)
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .bg(p.bg_raised)
                            .hover(|style| style.bg(p.bg_hover))
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(crate::theme::status_ink_for_hex(0x67e8f9, p))
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.menu_nav_index = None;
                                this.open_group_manager_modal(pid.clone(), window, cx);
                            }))
                            .child("Manage groups..."),
                        grp_hi == Some(group_count + 1),
                        p,
                    ));
                }
                card
            }
            ActiveHeaderPopover::Lifecycle => {
                use crate::ui_kit::{menu_divider, menu_item_row};

                let lc_hi = self.menu_nav_index;
                let options = [
                    SessionLifecycleState::Active,
                    SessionLifecycleState::OnHold,
                    SessionLifecycleState::Complete,
                    SessionLifecycleState::Dropped,
                ];
                let mut list_col = div().flex().flex_col().gap(px(2.0));
                for (idx, lc) in options.into_iter().enumerate() {
                    let raw_val = lifecycle_api_value(Some(lc));
                    let title = lifecycle_label(Some(lc));
                    let is_current = sess.lifecycle_state == Some(lc);
                    let sid = sess.id.clone();
                    list_col = list_col.child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                ("header-lifecycle-opt", idx),
                                None,
                                title,
                                false,
                                is_current,
                                is_current,
                                p,
                            ),
                            lc_hi == Some(idx),
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.menu_nav_index = None;
                                this.mutate_session_lifecycle(sid.clone(), raw_val, window, cx);
                            },
                        )),
                    );
                }

                if sess.lifecycle_state.is_some() {
                    let reset_sid = sess.id.clone();
                    list_col = list_col.child(menu_divider(p)).child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "header-lifecycle-reset-btn",
                                None,
                                "Clear state",
                                false,
                                false,
                                false,
                                p,
                            ),
                            lc_hi == Some(4),
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.menu_nav_index = None;
                                this.mutate_session_lifecycle(reset_sid.clone(), "", window, cx);
                            },
                        )),
                    );
                }

                div()
                    .w(px(216.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(p.menu_border)
                    .bg(p.menu_bg)
                    .p(px(5.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(list_col)
            }
            ActiveHeaderPopover::Labels => {
                let assigned: HashSet<&str> = sess.label_ids.iter().map(String::as_str).collect();
                let mut list_box = div()
                    .id("labels-popover-scroll")
                    .w_full()
                    .max_h(px(220.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&self.labels_popover_scroll)
                    .flex()
                    .flex_col()
                    .gap(px(4.0));

                let lbl_hi = self.menu_nav_index;
                let label_count = self.state.snapshot.labels.len();
                if self.state.snapshot.labels.is_empty() {
                    list_box = list_box.child(
                        div()
                            .px(px(8.0))
                            .py(px(6.0))
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("No labels yet."),
                    );
                } else {
                    for (idx, label) in self.state.snapshot.labels.iter().enumerate() {
                        let is_assigned = assigned.contains(label.id.as_str());
                        let dot_color = label_color_rgb(&label.color);
                        let sid = sess.id.clone();
                        let lid = label.id.clone();

                        list_box = list_box.child(crate::ui_kit::with_menu_focus_highlight(
                            div()
                                .id(("header-label-opt", idx))
                                .w_full()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(if is_assigned {
                                    rgb_alpha(dot_color, 0x80)
                                } else {
                                    p.border_hairline
                                })
                                .bg(if is_assigned {
                                    rgb_alpha(dot_color, 0x22)
                                } else {
                                    p.bg_raised
                                })
                                .hover(move |style| {
                                    style.bg(if is_assigned {
                                        rgb_alpha(dot_color, 0x33)
                                    } else {
                                        p.bg_hover
                                    })
                                })
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    this.toggle_session_label(sid.clone(), lid.clone(), window, cx);
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .child(
                                            div()
                                                .w(px(8.0))
                                                .h(px(8.0))
                                                .rounded_full()
                                                .flex_shrink_0()
                                                .bg(rgb(dot_color)),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .text_color(p.text_secondary)
                                                .child(label.name.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if is_assigned {
                                            crate::theme::status_ink_for_hex(0x93c5fd, p)
                                        } else {
                                            p.text_muted
                                        })
                                        .child(if is_assigned { "✓" } else { " " }),
                                ),
                            lbl_hi == Some(idx),
                            p,
                        ));
                    }
                }

                let mut card = div()
                    .w(px(270.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.bg_card)
                    .p(px(10.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_secondary)
                                    .child(format!(
                                        "Labels ({}/{MAX_LABELS_PER_SESSION})",
                                        assigned.len()
                                    )),
                            )
                            .child(
                                div()
                                    .id("header-labels-close-btn")
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .hover(|style| style.bg(p.bg_hover))
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.state.close_header_popover();
                                        this.state.metadata_error = None;
                                        cx.notify();
                                    }))
                                    .child("✕"),
                            ),
                    );

                if let Some(err) = self.state.metadata_error.as_deref() {
                    card = card.child(metadata_error_banner(err, p));
                }

                card.child(list_box)
                    .child(crate::ui_kit::with_menu_focus_highlight(
                        div()
                            .id("header-labels-manage-btn")
                            .pt(px(6.0))
                            .border_t_1()
                            .border_color(p.border_hairline)
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .bg(p.bg_raised)
                            .hover(|style| style.bg(p.bg_hover))
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.menu_nav_index = None;
                                this.open_label_manager_modal(window, cx);
                            }))
                            .child("Manage labels..."),
                        lbl_hi == Some(label_count),
                        p,
                    ))
            }
        };

        let vp = window.viewport_size();
        let (pos_left, pos_top) = if let Some(anchor) = self.header_popover_anchor {
            // Right-align the popover directly below the clicked header button.
            let ideal = Point::new(
                px((f32::from(anchor.x) - menu_size.0 + 20.0).max(12.0)),
                px(f32::from(anchor.y) + 16.0),
            );
            crate::ui_kit::clamp_menu_position(
                ideal,
                vp,
                gpui::size(px(menu_size.0), px(menu_size.1)),
            )
        } else {
            let ideal = Point::new(
                px((f32::from(vp.width) - menu_size.0 - 16.0).max(12.0)),
                px(56.0),
            );
            crate::ui_kit::clamp_menu_position(
                ideal,
                vp,
                gpui::size(px(menu_size.0), px(menu_size.1)),
            )
        };

        Some(
            div()
                .id("header-popover-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.close_header_popover();
                    this.header_popover_anchor = None;
                    this.state.metadata_error = None;
                    this.menu_nav_index = None;
                    cx.notify();
                }))
                .child(crate::motion::with_overlay_enter(
                    div()
                        .id("header-popover-card")
                        .occlude()
                        .absolute()
                        .left(pos_left)
                        .top(pos_top)
                        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .child(card),
                    "anim-header-popover",
                )),
        )
    }

    /// Closes `session_id` in the main app window when popping it out to a standalone window:
    /// closes its split pane if in a split layout, otherwise clears the active selection.
    fn close_session_in_main_window(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let scope = self.state.active_split_scope();
        let now_ms = now_epoch_ms();
        let matching_panes: Vec<String> = self
            .state
            .split_workspace
            .layout_for_scope(&scope)
            .filter(|layout| layout.is_split())
            .map(|layout| {
                layout
                    .list_leaves()
                    .into_iter()
                    .filter(|leaf| {
                        matches!(
                            &leaf.target,
                            crate::split_layout::SplitLeafTarget::Session { session_id: sid }
                                if sid == session_id
                        )
                    })
                    .map(|leaf| leaf.id.clone())
                    .collect()
            })
            .unwrap_or_default();

        if !matching_panes.is_empty() {
            let mut closed_any = false;
            if let Some(layout) = self
                .state
                .split_workspace
                .layout_for_scope_mut(&scope, now_ms)
            {
                for pane_id in &matching_panes {
                    if layout.close_pane(pane_id) {
                        closed_any = true;
                    }
                }
                if closed_any {
                    if let Some(next_sid) = layout.focused_session_id() {
                        self.state.select_session(next_sid);
                    } else {
                        self.state.selected_session_id = None;
                    }
                }
            }
            if closed_any {
                self.ensure_visible_split_sessions_loaded();
                self.sync_secondary_pane_scrolls();
                self.persist_split_layouts();
            }
        }

        if self.state.selected_session_id.as_deref() == Some(session_id) {
            self.state.selected_session_id = None;
            self.state.chat_view_mode = ChatViewMode::Chat;
            self.state.active_header_popover = ActiveHeaderPopover::None;
            self.chat_selection = None;
            if self.markdown_panel.is_open_for_session(session_id) {
                self.markdown_panel = crate::markdown_panel_state::MarkdownPanelState::default();
                self.right_pane_files_visible = false;
            }
        }

        self.sync_chat_list_reset();
        self.sync_inbox_list(false);
        self.sync_composer_state(cx);
        self.sync_subagent_polling(cx);
        self.handle_voice_target_changed(cx);
        cx.notify();
    }

    /// Opens a full-functional standalone GPUI window displaying `session_id`
    /// (chat, composer, streaming, header actions, modals, right pane) while
    /// sharing the same runtime/server/store, and closes the session in the main window.
    ///
    /// Window creation is deferred with `cx.defer` because `gpui::App::open_window`
    /// synchronously invokes `window.draw(cx)`; calling it directly from inside an
    /// `AgentDeskView` event listener could panic with a double-borrow.
    pub(crate) fn open_session_in_new_window(
        &mut self,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        let session = self
            .state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .cloned();
        let title = session
            .as_ref()
            .map(|s| {
                let t = s.title.trim();
                if t.is_empty() {
                    s.id.clone()
                } else {
                    t.to_string()
                }
            })
            .unwrap_or_else(|| session_id.clone());

        let paths = self.paths.clone();
        let acp = Arc::clone(&self.acp);
        let server_handle = self.server_handle.clone();
        let server_status = self.server_status.clone();
        let keep_awake = Arc::clone(&self.keep_awake);
        let settings_store = self.settings_store.clone();
        let auto_approve = Arc::clone(&self.auto_approve);
        let (det_tx, det_rx) = mpsc::channel();
        self.detached_acp_txs.push(det_tx);

        // Close/deselect the session in the main window so it moves cleanly to the new window.
        self.close_session_in_main_window(&session_id, cx);

        cx.defer(move |cx| {
            let bounds = gpui::Bounds::centered(None, gpui::size(px(960.0), px(740.0)), cx);
            let result = cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some(title.into()),
                        appears_transparent: false,
                        traffic_light_position: None,
                    }),
                    window_min_size: Some(gpui::size(px(560.0), px(420.0))),
                    ..Default::default()
                },
                move |window, cx| {
                    cx.new(|cx| {
                        AgentDeskView::new_detached(
                            paths,
                            acp,
                            det_rx,
                            server_handle,
                            server_status,
                            keep_awake,
                            settings_store,
                            auto_approve,
                            session_id,
                            window,
                            cx,
                        )
                    })
                },
            );
            if let Err(err) = result {
                eprintln!("warning: failed to open session window: {err}");
            }
        });
    }

    pub(crate) fn render_status_banners(&self, cx: &mut Context<Self>) -> Option<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let error = self.state.load_error.as_deref();
        let session_error = self
            .state
            .active_session_error()
            .filter(|sess_err| Some(*sess_err) != error);
        let subagent_error = self.state.subagent_error.as_deref();
        let metadata_error = (self.state.active_modal == ActiveModal::None
            && !matches!(
                self.state.active_header_popover,
                ActiveHeaderPopover::Labels | ActiveHeaderPopover::Group
            ))
        .then_some(self.state.metadata_error.as_deref())
        .flatten();
        let workflow_action_error = crate::workflow_view::workflow_action_error_for_status_banner(
            &self.state.chat_view_mode,
            &self.state.active_modal,
            self.state.workflows.action_error.as_deref(),
        );
        let editor_feedback = self.state.editor_feedback.as_ref();
        let warnings_summary = format_warnings_summary(&self.state.snapshot.warnings);
        if error.is_none()
            && session_error.is_none()
            && subagent_error.is_none()
            && metadata_error.is_none()
            && workflow_action_error.is_none()
            && editor_feedback.is_none()
            && warnings_summary.is_none()
        {
            return None;
        }

        let mut strip = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .flex_shrink_0();
        if let Some((ok, msg)) = editor_feedback {
            let (border, bg, text) = if *ok {
                (
                    crate::theme::status_ink_for_hex(0x166534, p),
                    crate::theme::status_tint_for_hex(0x16a34a, 0.110, p),
                    crate::theme::status_ink_for_hex(0x86efac, p),
                )
            } else {
                (
                    crate::theme::status_ink_for_hex(0x7f1d1d, p),
                    crate::theme::status_tint_for_hex(0xdc2626, 0.125, p),
                    crate::theme::status_ink_for_hex(0xfca5a5, p),
                )
            };
            strip = strip.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(border)
                    .bg(bg)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .text_xs()
                    .text_color(text)
                    .child(msg.clone())
                    .child(
                        div()
                            .id("editor-feedback-dismiss-btn")
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.editor_feedback = None;
                                cx.notify();
                            }))
                            .child("×"),
                    ),
            );
        }
        if let Some(err) = error {
            strip = strip.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(16.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(format!("Error: {err}")),
            );
        }
        if let Some(err) = session_error {
            strip = strip.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(16.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(format!("Session error: {err}")),
            );
        }
        if let Some(err) = metadata_error {
            strip = strip.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(16.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err.to_string()),
            );
        }
        if let Some(err) = subagent_error {
            let is_warning = self.subagent_error_is_stop_warning;
            strip = strip.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(16.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(if is_warning {
                        p.accent_amber_border
                    } else {
                        p.status_negative_border
                    })
                    .bg(if is_warning {
                        p.accent_amber_surface
                    } else {
                        p.status_negative_surface
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_xs()
                            .text_color(if is_warning {
                                crate::theme::status_ink_for_hex(0xfcd34d, p)
                            } else {
                                crate::theme::status_ink_for_hex(0xfca5a5, p)
                            })
                            .child(err.to_string()),
                    )
                    .child(
                        div()
                            .id("subagent-error-dismiss-btn")
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .hover(|style| {
                                style.bg(crate::theme::status_tint_for_hex(0xffffff, 0.078, p))
                            })
                            .cursor_pointer()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.subagent_error = None;
                                this.subagent_error_is_stop_warning = false;
                                this.subagent_error_from_stop = false;
                                cx.notify();
                            }))
                            .child("×"),
                    ),
            );
        }
        if let Some(err) = workflow_action_error {
            strip = strip.child(self.render_workflow_action_error_banner(
                "chat-wf-dismiss-action-err",
                format!("Workflow error: {err}"),
                cx,
            ));
        }
        if let Some(summary) = warnings_summary {
            strip = strip.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(16.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                    .child(format!("Cảnh báo: {summary}")),
            );
        }
        Some(strip)
    }

    pub(crate) fn render_pending_permissions(
        &self,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let perms = self.state.pending_permissions_for_active();
        if perms.is_empty() {
            return None;
        }

        let has_wizard = perms.iter().any(|perm| !perm.questions.is_empty());
        let mut cards = div().w_full().flex().flex_col().gap(px(8.0));
        for perm in perms {
            cards = cards.child(self.render_permission_card(perm, now_ms, cx));
        }

        Some(
            div()
                .id("pending-perms-scroll")
                .w_full()
                .flex_shrink_0()
                .max_h(px(if has_wizard { 360.0 } else { 280.0 }))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .px(px(16.0))
                .pt(px(10.0))
                .pb(px(6.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .bg(p.bg_session_detail)
                .child(cards),
        )
    }

    fn render_permission_card(
        &self,
        perm: &PendingPermissionInfo,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        if !perm.questions.is_empty() {
            return self.render_question_wizard_card(perm, now_ms, cx);
        }

        let perm_id = perm.id.clone();
        let expanded = self.expanded_perm_args.contains(&perm_id);
        let rel_time = format_relative_time(perm.created_at_ms, now_ms);
        let tool_name = if perm.tool_name.trim().is_empty() {
            "tool".to_string()
        } else {
            perm.tool_name.clone()
        };

        let mut header_left = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .min_w(px(0.0))
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0xf59e0b, 0.400, p))
                    .bg(crate::theme::status_tint_for_hex(0xf59e0b, 0.149, p))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(crate::theme::status_ink_for_hex(0xf59e0b, p))
                    .child("Needs approval"),
            );
        if let Some(sub_badge) = permission_subagent_badge_label(perm) {
            header_left = header_left.child(
                div()
                    .flex_shrink_0()
                    .max_w(px(220.0))
                    .truncate()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0x06b6d4, 0.400, p))
                    .bg(crate::theme::status_tint_for_hex(0x06b6d4, 0.125, p))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(crate::theme::status_ink_for_hex(0x67e8f9, p))
                    .child(sub_badge),
            );
        }
        header_left = header_left.child(
            div()
                .truncate()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(crate::theme::status_ink_for_hex(0xfef3c7, p))
                .child(tool_name),
        );

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(header_left)
            .when(!rel_time.is_empty(), |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(rel_time),
                )
            });

        let mut card = div()
            .w_full()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(crate::theme::status_tint_for_hex(0xf59e0b, 0.533, p))
            .bg(p.accent_amber_surface)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(header);

        if !perm.summary.trim().is_empty() {
            card = card.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfde68a, p))
                    .child(perm.summary.clone()),
            );
        }

        if !perm.args_json.trim().is_empty() {
            let toggle_id = perm_id.clone();
            let toggle_label = if expanded {
                "Hide args ▾"
            } else {
                "Show args ▸"
            };
            card = card.child(
                div().flex().child(
                    div()
                        .id(SharedString::from(format!("perm-args-toggle-{perm_id}")))
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .bg(crate::theme::status_tint_for_hex(0x272013, 0.16, p))
                        .hover(|style| {
                            style.bg(crate::theme::status_tint_for_hex(0x3a2e1a, 0.16, p))
                        })
                        .cursor_pointer()
                        .text_xs()
                        .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_toggle_permission_args(&toggle_id, cx);
                        }))
                        .child(toggle_label),
                ),
            );

            if expanded {
                card = card.child(
                    div()
                        .id(SharedString::from(format!("perm-args-scroll-{perm_id}")))
                        .w_full()
                        .min_w(px(0.0))
                        .max_h(px(160.0))
                        .overflow_y_scroll()
                        .overflow_x_hidden()
                        .p(px(8.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_strong)
                        .bg(p.bg_session_detail)
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(perm.args_json.clone()),
                );
            }
        }

        let allow_id = perm_id.clone();
        let deny_id = perm_id.clone();
        let mut actions = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .id(SharedString::from(format!("perm-allow-{perm_id}")))
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(p.status_positive)
                    .hover(|style| {
                        style.bg(Rgba {
                            a: 0.85,
                            ..p.status_positive
                        })
                    })
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.btn_primary_ink)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_permission_decision(&allow_id, true, cx);
                    }))
                    .child("Allow"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("perm-deny-{perm_id}")))
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(p.status_negative)
                    .hover(|style| {
                        style.bg(Rgba {
                            a: 0.85,
                            ..p.status_negative
                        })
                    })
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.btn_primary_ink)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_permission_decision(&deny_id, false, cx);
                    }))
                    .child("Deny"),
            );

        if let Some((parent_id, sub_id)) =
            permission_view_subagent_target(perm, &self.state.chat_view_mode)
        {
            actions = actions.child(
                div()
                    .id(SharedString::from(format!("perm-view-subagent-{perm_id}")))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0x06b6d4, 0.400, p))
                    .bg(crate::theme::status_tint_for_hex(0x06b6d4, 0.118, p))
                    .hover(|style| style.bg(crate::theme::status_tint_for_hex(0x06b6d4, 0.200, p)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(crate::theme::status_ink_for_hex(0x67e8f9, p))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.handle_open_subagent(parent_id.clone(), sub_id.clone(), window, cx);
                    }))
                    .child("View subagent"),
            );
        }

        card.child(actions)
    }

    fn render_question_wizard_card(
        &self,
        perm: &PendingPermissionInfo,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let perm_id = perm.id.clone();
        let total = perm.questions.len();
        let draft = self.state.question_drafts.get(&perm_id);
        let step_index = draft
            .map_or(0, |d| d.step_index)
            .min(total.saturating_sub(1));
        let current_q = &perm.questions[step_index];
        let selected_options = draft.and_then(|d| d.selected_options.get(&step_index));
        let is_last = step_index.saturating_add(1) >= total;
        let can_proceed = self.state.is_question_step_answered(&perm_id, step_index);
        let is_active_wizard = self.active_wizard_perm_id.as_deref() == Some(perm_id.as_str());
        let rel_time = format_relative_time(perm.created_at_ms, now_ms);

        let mut left_header = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .min_w(px(0.0))
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0xf59e0b, 0.400, p))
                    .bg(crate::theme::status_tint_for_hex(0xf59e0b, 0.149, p))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(crate::theme::status_ink_for_hex(0xf59e0b, p))
                    .child(format!(
                        "Question · {}/{}",
                        step_index.saturating_add(1),
                        total
                    )),
            );

        if current_q.is_multi_select {
            left_header = left_header.child(
                div()
                    .flex_shrink_0()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0x3b82f6, 0.400, p))
                    .bg(crate::theme::status_tint_for_hex(0x3b82f6, 0.133, p))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                    .child("Multi-select"),
            );
        }

        if let Some(sub_badge) = permission_subagent_badge_label(perm) {
            left_header = left_header.child(
                div()
                    .flex_shrink_0()
                    .max_w(px(220.0))
                    .truncate()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0x06b6d4, 0.400, p))
                    .bg(crate::theme::status_tint_for_hex(0x06b6d4, 0.125, p))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(crate::theme::status_ink_for_hex(0x67e8f9, p))
                    .child(sub_badge),
            );
        }

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(left_header)
            .when(!rel_time.is_empty(), |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(rel_time),
                )
            });

        let mut card = div()
            .w_full()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(crate::theme::status_tint_for_hex(0xf59e0b, 0.533, p))
            .bg(p.accent_amber_surface)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(header)
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .child(current_q.question.clone()),
            );

        if !current_q.options.is_empty() {
            let mut opts_box = div().w_full().flex().flex_col().gap(px(4.0));
            for (opt_idx, opt) in current_q.options.iter().enumerate() {
                let is_selected =
                    selected_options.is_some_and(|opts| opts.iter().any(|item| item == opt));
                let (recommended, label) = split_recommended_option(opt);
                let opt_perm_id = perm_id.clone();
                let opt_val = opt.clone();
                let is_multi_select = current_q.is_multi_select;

                let mut marker = div()
                    .w(px(14.0))
                    .h(px(14.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .when(!is_multi_select, |el| el.rounded_full())
                    .when(is_multi_select, |el| el.rounded(px(4.0)));
                if is_selected {
                    marker = marker
                        .border_color(p.focus_ring)
                        .bg(p.btn_primary_bg)
                        .text_size(px(10.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.btn_primary_ink)
                        .child("✓");
                } else {
                    marker = marker.border_color(p.border_strong).bg(p.bg_raised);
                }

                let mut row = div()
                    .id(SharedString::from(format!(
                        "wizard-opt-{perm_id}-{step_index}-{opt_idx}"
                    )))
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if is_selected {
                        crate::theme::status_tint_for_hex(0x3b82f6, 0.502, p)
                    } else {
                        p.border_hairline
                    })
                    .bg(if is_selected {
                        crate::theme::status_tint_for_hex(0x2563eb, 0.149, p)
                    } else {
                        p.bg_raised
                    })
                    .hover(move |style| {
                        style.bg(if is_selected {
                            crate::theme::status_tint_for_hex(0x2563eb, 0.212, p)
                        } else {
                            p.bg_hover
                        })
                    })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_toggle_question_option(
                            &opt_perm_id,
                            step_index,
                            &opt_val,
                            is_multi_select,
                            cx,
                        );
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(marker)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_xs()
                                    .text_color(if is_selected {
                                        p.text_primary
                                    } else {
                                        p.text_secondary
                                    })
                                    .child(label),
                            ),
                    );

                if recommended {
                    row = row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(crate::theme::status_tint_for_hex(0x22c55e, 0.400, p))
                            .bg(crate::theme::status_tint_for_hex(0x22c55e, 0.133, p))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(crate::theme::status_ink_for_hex(0x4ade80, p))
                            .child("Recommended"),
                    );
                }

                opts_box = opts_box.child(row);
            }
            card = card.child(opts_box);
        }

        if is_active_wizard {
            card = card.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .child(self.wizard_input.clone()),
            );
        } else {
            let activate_id = perm_id.clone();
            card = card.child(
                div().flex().child(
                    div()
                        .id(SharedString::from(format!("wizard-activate-{perm_id}")))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_strong)
                        .bg(p.bg_raised)
                        .hover(|style| style.bg(p.bg_hover))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.handle_select_wizard_card(activate_id.clone(), window, cx);
                        }))
                        .child("Select to answer this card"),
                ),
            );
        }

        let mut actions = div().flex().items_center().gap(px(8.0));
        if step_index > 0 {
            let back_id = perm_id.clone();
            actions = actions.child(
                div()
                    .id(SharedString::from(format!("wizard-back-{perm_id}")))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.bg_raised)
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_step_question(&back_id, -1, total, cx);
                    }))
                    .child("Back"),
            );
        }

        let primary_label = if is_last { "Submit answers" } else { "Next" };
        let mut primary_btn = div()
            .id(SharedString::from(format!("wizard-next-{perm_id}")))
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .child(primary_label);
        if can_proceed {
            let next_id = perm_id.clone();
            primary_btn = primary_btn
                .bg(p.btn_primary_bg)
                .hover(|style| style.bg(p.btn_primary_hover))
                .cursor_pointer()
                .text_color(p.btn_primary_ink)
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if is_last {
                        this.handle_submit_question_answers(&next_id, cx);
                    } else {
                        this.handle_step_question(&next_id, 1, total, cx);
                    }
                }));
        } else {
            primary_btn = primary_btn.bg(p.bg_hover).text_color(p.text_muted);
        }

        let skip_id = perm_id.clone();
        let skip_btn = div()
            .id(SharedString::from(format!("wizard-skip-{perm_id}")))
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(p.status_negative)
            .hover(|style| {
                style.bg(Rgba {
                    a: 0.85,
                    ..p.status_negative
                })
            })
            .cursor_pointer()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.btn_primary_ink)
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.handle_permission_decision(&skip_id, false, cx);
            }))
            .child("Skip");

        actions = actions.child(primary_btn).child(skip_btn);
        if let Some((parent_id, sub_id)) =
            permission_view_subagent_target(perm, &self.state.chat_view_mode)
        {
            actions = actions.child(
                div()
                    .id(SharedString::from(format!(
                        "wizard-view-subagent-{perm_id}"
                    )))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0x06b6d4, 0.400, p))
                    .bg(crate::theme::status_tint_for_hex(0x06b6d4, 0.118, p))
                    .hover(|style| style.bg(crate::theme::status_tint_for_hex(0x06b6d4, 0.200, p)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(crate::theme::status_ink_for_hex(0x67e8f9, p))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.handle_open_subagent(parent_id.clone(), sub_id.clone(), window, cx);
                    }))
                    .child("View subagent"),
            );
        }
        card.child(actions)
    }

    pub(crate) fn render_composer_queue_strip(&self, cx: &mut Context<Self>) -> Option<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        if self.state.new_session_draft.is_some() {
            return None;
        }
        let session_id = self.state.selected_session_id.as_ref()?.clone();
        let queued = self.state.queued_prompts_for_active();
        if queued.is_empty() {
            return None;
        }

        let count = queued.len();
        let is_local_turn_active = self.state.is_local_turn_active(&session_id);
        let header_text = if is_local_turn_active {
            format!("Queue ({count}) · Auto-sends when idle")
        } else {
            format!("Queue ({count}) · Paused")
        };

        let mut header = div()
            .px(px(10.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if is_local_turn_active {
                        crate::theme::status_ink_for_hex(0x93c5fd, p)
                    } else {
                        crate::theme::status_ink_for_hex(0xfcd34d, p)
                    })
                    .child(header_text),
            );

        if count > 1 {
            let clear_sid = session_id.clone();
            header = header.child(
                div()
                    .id("composer-queue-clear-all")
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .bg(p.bg_raised)
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_clear_queued_prompts(clear_sid.clone(), cx);
                    }))
                    .child("Clear all"),
            );
        }

        let mut list_box = div()
            .id("composer-queue-scroll")
            .w_full()
            .max_h(px(140.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(4.0));

        for (idx, item) in queued.into_iter().enumerate() {
            let preview = collapse_whitespace_single_line(&item.prompt);
            let q_id = item.id;

            let mut left = div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .flex_1()
                .min_w(px(0.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_muted)
                        .child(format!("#{}", idx + 1)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(preview),
                );

            if !item.attachments.is_empty() {
                left = left.child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(p.bg_raised)
                        .text_xs()
                        .text_color(crate::theme::status_ink_for_hex(0x7dd3fc, p))
                        .child(format!("📎 {}", item.attachments.len())),
                );
            }

            if let Some(model_id) = item.model.as_deref() {
                left = left.child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(140.0))
                        .truncate()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(p.bg_hover)
                        .text_xs()
                        .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                        .child(self.state.model_display_label(Some(model_id))),
                );
            }

            let mut actions = div().flex().items_center().gap(px(4.0)).flex_shrink_0();
            if !is_local_turn_active {
                let send_sid = session_id.clone();
                actions = actions.child(
                    div()
                        .id(SharedString::from(format!("queue-send-now-{q_id}")))
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(p.btn_primary_bg)
                        .hover(|style| style.bg(p.btn_primary_hover))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.btn_primary_ink)
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_send_queued_now(send_sid.clone(), q_id, cx);
                        }))
                        .child("Send now"),
                );
            }

            let edit_sid = session_id.clone();
            let remove_sid = session_id.clone();
            actions = actions
                .child(
                    div()
                        .id(SharedString::from(format!("queue-edit-{q_id}")))
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(p.bg_raised)
                        .hover(|style| style.bg(p.bg_hover))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_secondary)
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.handle_edit_queued_prompt(edit_sid.clone(), q_id, window, cx);
                        }))
                        .child("Edit"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("queue-remove-{q_id}")))
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(p.status_negative_surface)
                        .hover(|style| {
                            style.bg(Rgba {
                                a: 0.24,
                                ..p.status_negative
                            })
                        })
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_remove_queued_prompt(remove_sid.clone(), q_id, cx);
                        }))
                        .child("Remove"),
                );

            list_box = list_box.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(left)
                    .child(actions),
            );
        }

        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(16.0))
                .pt(px(8.0))
                .pb(px(4.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .bg(p.bg_session_detail)
                .child(
                    div()
                        .w_full()
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_card)
                        .flex()
                        .flex_col()
                        .child(header)
                        .child(list_box),
                ),
        )
    }

    /// Unified Go-style `AgentModelPicker` dropdown with a top coding-agent logo tab bar
    /// and a scrollable model list directly underneath, anchored above the composer trigger pill.
    fn render_unified_agent_model_popover(
        &self,
        show_agent_tabs: bool,
        popover_width: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        use crate::icons::{IconName, agent_logo, icon};

        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let tinted = |color: Rgba, alpha: f32| Rgba { a: alpha, ..color };
        let active_agent = self.state.active_composer_agent_type();
        let agent_models = self.state.models_for_agent(&active_agent);
        let agent_default_id = self.state.default_model_id_for_agent(&active_agent);
        let active_effective = self.state.effective_model_for_active();
        let has_explicit_override = if self.state.new_session_draft.is_some() {
            self.state.draft_selected_model.is_some()
        } else {
            self.state
                .selected_session_id
                .as_deref()
                .is_some_and(|sid| self.state.selected_model_by_session.contains_key(sid))
        };
        let default_selected = !has_explicit_override;
        let is_refreshing = self.state.models_refreshing;
        let is_model_locked = agent_model_locked(&active_agent);
        let search_query = self.state.model_picker_search.clone();
        let has_search_query = !search_query.trim().is_empty();
        let filtered_models = WorkspaceState::filter_agent_models(agent_models, &search_query);
        let show_search_bar = !is_model_locked && !agent_models.is_empty();

        let mut card = div()
            .w_full()
            .max_w(px(340.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.menu_border)
            .bg(p.menu_bg)
            .overflow_hidden()
            .flex()
            .flex_col();

        if show_agent_tabs {
            let mut tab_bar = div()
                .w_full()
                .px(px(6.0))
                .py(px(6.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .items_center()
                .gap(px(4.0));
            for agent in [
                AgentType::Antigravity,
                AgentType::OpenCode,
                AgentType::Codex,
                AgentType::Cline,
                AgentType::Cursor,
                AgentType::Devin,
            ]
            .into_iter()
            .filter(|a| self.state.is_agent_enabled(a) || *a == active_agent)
            {
                let is_sel = agent == active_agent;
                let row_id = match agent {
                    AgentType::Antigravity => "agent-picker-row-antigravity",
                    AgentType::Cline => "agent-picker-row-cline",
                    AgentType::Cursor => "agent-picker-row-cursor",
                    AgentType::Devin => "agent-picker-row-devin",
                    AgentType::OpenCode => "agent-picker-row-opencode",
                    AgentType::Codex => "agent-picker-row-codex",
                    _ => "agent-picker-row-other",
                };
                let chosen = agent.clone();
                let hover_bg = p.menu_hover_bg;
                tab_bar = tab_bar.child(
                    div()
                        .id(row_id)
                        .flex_1()
                        .h(px(32.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(if is_sel {
                            p.accent_primary
                        } else {
                            Rgba {
                                a: 0.0,
                                ..p.border_hairline
                            }
                        })
                        .bg(if is_sel {
                            tinted(p.accent_primary, 0.14)
                        } else {
                            Rgba {
                                a: 0.0,
                                ..p.menu_bg
                            }
                        })
                        .hover(move |s| {
                            s.bg(if is_sel {
                                tinted(p.accent_primary, 0.18)
                            } else {
                                hover_bg
                            })
                        })
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.handle_set_session_target_agent(chosen.clone(), cx);
                            if this.state.agent_picker_open || this.state.model_picker_open {
                                this.focus_model_picker_target(window, cx);
                            }
                        }))
                        .child(agent_logo(
                            &agent,
                            if is_sel {
                                p.text_primary
                            } else {
                                p.text_secondary
                            },
                            px(16.0),
                        )),
                );
            }
            card = card.child(tab_bar);
        }

        let header = div()
            .px(px(10.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(agent_logo(&active_agent, p.text_secondary, px(13.0)))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_secondary)
                            .child(format!("Models · {}", active_agent.display_name())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .when(!is_model_locked, |el| {
                        el.child(
                            div()
                                .id("model-picker-refresh-btn")
                                .w(px(22.0))
                                .h(px(22.0))
                                .rounded(px(5.0))
                                .hover(|s| s.bg(p.menu_hover_bg))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.handle_refresh_models(cx);
                                }))
                                .child(icon(
                                    IconName::RefreshCw,
                                    if is_refreshing {
                                        p.accent_primary
                                    } else {
                                        p.text_muted
                                    },
                                    px(12.0),
                                )),
                        )
                    })
                    .child(
                        div()
                            .id("agent-picker-close-btn")
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(5.0))
                            .hover(|s| s.bg(p.menu_hover_bg))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.handle_close_composer_pickers(cx);
                            }))
                            .child(icon(IconName::X, p.text_muted, px(12.0))),
                    ),
            );
        card = card.child(header);

        if show_search_bar {
            let search_bar = div()
                .w_full()
                .px(px(8.0))
                .py(px(6.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .child(
                    div()
                        .w_full()
                        .h(px(30.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_strong)
                        .bg(p.bg_raised)
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(IconName::Search, p.text_muted, px(13.0)).flex_shrink_0())
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .child(self.model_search_input.clone()),
                        )
                        .when(has_search_query, |el| {
                            el.child(
                                div()
                                    .id("model-picker-search-clear-btn")
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded(px(4.0))
                                    .hover(|s| s.bg(p.menu_hover_bg))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.clear_model_search_input(cx);
                                        let handle =
                                            this.model_search_input.read(cx).focus_handle().clone();
                                        window.focus(&handle);
                                        cx.notify();
                                    }))
                                    .child(icon(IconName::X, p.text_muted, px(11.0))),
                            )
                        }),
                );
            card = card.child(search_bar);
        }

        let mut list_box = div()
            .id("model-picker-scroll")
            .w_full()
            .max_h(px(240.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.model_picker_scroll)
            .p(px(5.0))
            .flex()
            .flex_col()
            .gap(px(2.0));
        let highlighted_opt = self.model_picker_nav_index;

        if let Some(err) = self.state.models_refresh_error.as_deref() {
            list_box = list_box.child(
                div()
                    .w_full()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(p.status_negative_surface)
                    .text_xs()
                    .text_color(p.status_negative_ink)
                    .child(err.to_string()),
            );
        }

        if is_model_locked {
            list_box = list_box.child(
                div()
                    .px(px(8.0))
                    .py(px(8.0))
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(format!(
                        "{} uses its configured CLI default model.",
                        active_agent.display_name()
                    )),
            );
        } else {
            if !has_search_query {
                let def_label = agent_default_id
                    .as_deref()
                    .map(|id| {
                        self.state
                            .model_display_label_for_agent(&active_agent, Some(id))
                    })
                    .unwrap_or_else(|| "Default".to_string());
                let default_highlighted = highlighted_opt == Some(0);
                list_box = list_box.child(crate::ui_kit::with_menu_focus_highlight(
                    div()
                        .id("model-option-default")
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(Rgba {
                            a: 0.0,
                            ..p.menu_bg
                        })
                        .bg(if default_selected {
                            p.menu_active_bg
                        } else {
                            Rgba {
                                a: 0.0,
                                ..p.menu_bg
                            }
                        })
                        .hover(|s| s.bg(p.menu_hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.handle_select_model(None, window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if default_selected || default_highlighted {
                                            p.text_primary
                                        } else {
                                            p.text_secondary
                                        })
                                        .child(format!("Default · {def_label}")),
                                ),
                        )
                        .when(default_selected, |el| {
                            el.child(icon(IconName::Check, p.accent_primary, px(13.0)))
                        }),
                    default_highlighted,
                    p,
                ));
            }

            if agent_models.is_empty() {
                list_box = list_box.child(
                    div()
                        .px(px(8.0))
                        .py(px(6.0))
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("No model list loaded yet. Click refresh to fetch."),
                );
            } else if filtered_models.is_empty() {
                list_box = list_box.child(
                    div()
                        .px(px(8.0))
                        .py(px(10.0))
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(format!("No models match \"{}\".", search_query.trim())),
                );
            } else {
                for (idx, model) in filtered_models.into_iter().enumerate() {
                    let is_selected = has_explicit_override
                        && active_effective.as_deref() == Some(model.id.as_str());
                    let is_default_tag =
                        model.is_default || agent_default_id.as_deref() == Some(model.id.as_str());
                    let display_name = if model.name.trim().is_empty() {
                        model.id.clone()
                    } else {
                        model.name.clone()
                    };
                    let model_id = model.id.clone();
                    let opt_idx = if has_search_query { idx } else { idx + 1 };
                    let is_highlighted = highlighted_opt == Some(opt_idx);
                    list_box = list_box.child(crate::ui_kit::with_menu_focus_highlight(
                        div()
                            .id(("model-option", idx))
                            .w_full()
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(Rgba {
                                a: 0.0,
                                ..p.menu_bg
                            })
                            .bg(if is_selected {
                                p.menu_active_bg
                            } else {
                                Rgba {
                                    a: 0.0,
                                    ..p.menu_bg
                                }
                            })
                            .hover(|s| s.bg(p.menu_hover_bg))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.handle_select_model(Some(model_id.clone()), window, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.5))
                                            .font_weight(if is_selected {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_selected || is_highlighted {
                                                p.text_primary
                                            } else {
                                                p.text_secondary
                                            })
                                            .child(display_name),
                                    )
                                    .when(is_default_tag, |el| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded(px(4.0))
                                                .bg(p.bg_raised)
                                                .text_size(px(10.0))
                                                .text_color(p.text_muted)
                                                .child("Default"),
                                        )
                                    }),
                            )
                            .when(is_selected, |el| {
                                el.child(icon(IconName::Check, p.accent_primary, px(13.0)))
                            }),
                        is_highlighted,
                        p,
                    ));
                }
            }
        }

        div()
            .id("agent-model-picker-popover")
            .occlude()
            .absolute()
            .bottom(px(36.0))
            .left(px(0.0))
            .w(px(popover_width))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(|_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(card.child(list_box))
    }

    fn render_composer_attach_modal(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        if self.state.active_modal != ActiveModal::None
            || !self.state.workflows.attach_popover_open
            || is_workflow_attach_disabled(&self.state)
        {
            return None;
        }

        let (proj_name, ws_path) = active_attach_project_context(&self.state);
        let project_templates = filter_workflow_templates_for_project(
            &self.state.workflows.templates,
            proj_name,
            ws_path,
        );
        let has_saved_templates = !project_templates.is_empty();
        let show_search = project_templates.len() >= WORKFLOW_ATTACH_SEARCH_MIN_TEMPLATES;
        let filtered_templates = filter_workflow_templates_by_query(
            &project_templates,
            &self.state.workflows.attach_popover_search_query,
        );
        let presets = if has_saved_templates {
            Vec::new()
        } else {
            workflow_starter_presets()
        };

        let attachable = collect_workflow_attachable_sessions(
            &self.state,
            active_attach_workspace_filter(&self.state),
            composer_attach_exclude_session_id(&self.state),
        );
        let handoff_opt = attachable
            .iter()
            .find(|opt| opt.disabled_reason.is_none())
            .cloned();
        let active_template_id = self
            .state
            .workflows
            .attach
            .as_ref()
            .and_then(|attach| attach.template_id.as_deref());

        let header =
            div()
                .px(px(14.0))
                .py(px(12.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .items_start()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .border_1()
                                        .border_color(crate::theme::status_tint_for_hex(
                                            0x3b82f6, 0.333, p,
                                        ))
                                        .bg(crate::theme::status_tint_for_hex(0x2563eb, 0.149, p))
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                                        .child("⛓"),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child("Chain next steps"),
                                ),
                        )
                        .child(div().text_xs().text_color(p.text_muted).child(
                            "Build custom follow-up steps or quickly pick a saved template.",
                        )),
                )
                .child(
                    div()
                        .id("wf-attach-popover-close-btn")
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(p.bg_raised)
                        .hover(|style| style.bg(p.bg_hover))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(p.text_muted)
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.handle_close_composer_pickers(cx);
                            let focus_handle = this.composer.read(cx).focus_handle().clone();
                            window.focus(&focus_handle);
                        }))
                        .child("✕"),
                );

        let highlighted_idx = self.menu_nav_index;
        let has_handoff = handoff_opt.is_some();
        let mut quick_actions =
            div()
                .p(px(10.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(crate::ui_kit::with_menu_focus_highlight(
                    div()
                        .id("wf-attach-custom")
                        .w_full()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .hover(|style| style.bg(p.bg_hover))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.menu_nav_index = None;
                            this.clear_wf_attach_search_input(cx);
                            this.open_workflow_attach_modal_with_draft(
                                Some(WorkflowAttachDraft::from_custom()),
                                window,
                                cx,
                            );
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .flex_1()
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .w(px(26.0))
                                        .h(px(26.0))
                                        .rounded(px(7.0))
                                        .bg(crate::theme::status_tint_for_hex(0x2563eb, 0.18, p))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                                        .child("+"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.0))
                                        .min_w(px(0.0))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.text_primary)
                                                .child("Custom follow-up steps"),
                                        )
                                        .child(div().text_xs().text_color(p.text_muted).child(
                                            "Continue on this session or open a new session",
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child("→"),
                        ),
                    highlighted_idx == Some(0),
                    p,
                ));

        // Go parity (`WorkflowAttachControl.tsx`): only render Hand off when a selectable target exists.
        if let Some(target_opt) = handoff_opt {
            let target_id = target_opt.id.clone();
            let target_subtitle = format!(
                "Continue in \"{}\" · {}",
                truncate_chars(&target_opt.title, 34),
                target_opt.status_hint
            );
            quick_actions = quick_actions.child(crate::ui_kit::with_menu_focus_highlight(
                div()
                    .id("wf-attach-handoff")
                    .w_full()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.menu_nav_index = None;
                        this.clear_wf_attach_search_input(cx);
                        let found = this
                            .state
                            .snapshot
                            .sessions
                            .iter()
                            .find(|sess| sess.id == target_id)
                            .or_else(|| this.state.synthetic_sessions.get(&target_id))
                            .cloned();
                        if let Some(sess) = found {
                            this.open_workflow_attach_modal_with_draft(
                                Some(WorkflowAttachDraft::from_existing_session(&sess)),
                                window,
                                cx,
                            );
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .bg(crate::theme::status_tint_for_hex(0x10b981, 0.18, p))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(crate::theme::status_ink_for_hex(0x6ee7b7, p))
                                    .child("→"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text_primary)
                                            .child("Hand off to existing session"),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(p.text_muted)
                                            .child(target_subtitle),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("→"),
                    ),
                highlighted_idx == Some(1),
                p,
            ));
        }

        let mut section_bar = div()
            .px(px(12.0))
            .pt(px(10.0))
            .pb(px(6.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child(if has_saved_templates {
                        format!("Saved templates ({})", project_templates.len())
                    } else {
                        "Starter presets".to_string()
                    }),
            );
        if show_search {
            section_bar = section_bar.child(
                div()
                    .w_full()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .child(self.wf_attach_search_input.clone()),
            );
        }

        let mut list_box = div()
            .id("wf-attach-templates-scroll")
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .max_h(px(300.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .px(px(10.0))
            .pb(px(10.0))
            .flex()
            .flex_col()
            .gap(px(4.0));

        let list_base_idx = 1usize + usize::from(has_handoff);
        if has_saved_templates {
            if filtered_templates.is_empty() {
                list_box = list_box.child(
                    div()
                        .px(px(10.0))
                        .py(px(14.0))
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("No matching workflow templates found"),
                );
            } else {
                for (tpl_idx, tpl) in filtered_templates.iter().enumerate() {
                    let tpl_highlighted = highlighted_idx == Some(list_base_idx + tpl_idx);
                    let tpl_clone = tpl.clone();
                    let is_selected = active_template_id == Some(tpl.id.as_str());
                    let step_label = if tpl.steps.len() == 1 {
                        "1 step".to_string()
                    } else {
                        format!("{} steps", tpl.steps.len())
                    };
                    let step_summary = format_workflow_step_summary(&tpl.steps);
                    let meta = if step_summary.is_empty() {
                        step_label
                    } else {
                        format!("{step_label} · {step_summary}")
                    };
                    let default_proj = tpl.default_project_name.trim().to_string();

                    let mut head_row = div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .min_w(px(0.0))
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_selected {
                                    p.text_primary
                                } else {
                                    p.text_secondary
                                })
                                .child(tpl.name.clone()),
                        );
                    if !default_proj.is_empty() {
                        head_row = head_row.child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(p.bg_hover)
                                .text_size(px(10.0))
                                .text_color(p.text_muted)
                                .child(default_proj),
                        );
                    }

                    let mut row = crate::ui_kit::with_menu_focus_highlight(
                        div()
                            .id(SharedString::from(format!("wf-attach-template-{}", tpl.id)))
                            .w_full()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(if is_selected {
                                crate::theme::status_tint_for_hex(0x3b82f6, 0.502, p)
                            } else {
                                p.border_hairline
                            })
                            .bg(if is_selected {
                                crate::theme::status_tint_for_hex(0x2563eb, 0.200, p)
                            } else {
                                p.bg_raised
                            })
                            .hover(move |style| {
                                style.bg(if is_selected {
                                    crate::theme::status_tint_for_hex(0x2563eb, 0.267, p)
                                } else {
                                    p.bg_hover
                                })
                            })
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.menu_nav_index = None;
                                this.state.workflows.set_attach(Some(
                                    WorkflowAttachDraft::from_template(&tpl_clone),
                                ));
                                this.clear_wf_attach_search_input(cx);
                                this.sync_composer_state(cx);
                                let focus_handle = this.composer.read(cx).focus_handle().clone();
                                window.focus(&focus_handle);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(head_row)
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(11.0))
                                            .text_color(p.text_muted)
                                            .child(meta),
                                    ),
                            ),
                        tpl_highlighted,
                        p,
                    );

                    if is_selected {
                        row = row.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                                .child("✓"),
                        );
                    }

                    list_box = list_box.child(row);
                }
            }
        } else {
            for (preset_idx, preset) in presets.iter().enumerate() {
                let preset_highlighted = highlighted_idx == Some(list_base_idx + preset_idx);
                let preset_clone = preset.clone();
                let step_label = if preset.steps.len() == 1 {
                    "1 step".to_string()
                } else {
                    format!("{} steps", preset.steps.len())
                };
                let step_summary = format_workflow_step_summary(&preset.steps);
                let meta = format!("{step_label} · {step_summary}");

                let row = crate::ui_kit::with_menu_focus_highlight(
                    div()
                        .id(SharedString::from(format!(
                            "wf-attach-preset-{}",
                            preset.key
                        )))
                        .w_full()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .hover(|style| style.bg(p.bg_hover))
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.menu_nav_index = None;
                            this.state.workflows.set_attach(Some(
                                WorkflowAttachDraft::from_starter_preset(&preset_clone),
                            ));
                            this.clear_wf_attach_search_input(cx);
                            this.sync_composer_state(cx);
                            let focus_handle = this.composer.read(cx).focus_handle().clone();
                            window.focus(&focus_handle);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child(format!("{} (Preset)", preset.name)),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child(meta),
                        ),
                    preset_highlighted,
                    p,
                );
                list_box = list_box.child(row);
            }
        }

        let vp = window.viewport_size();
        let max_modal_w = (f32::from(vp.width) - 40.0).max(280.0);
        let max_modal_h = (f32::from(vp.height) - 40.0).max(240.0);

        let dialog = div()
            .id("wf-attach-popover")
            .w(px(500.0))
            .max_w(px(max_modal_w))
            .max_h(px(max_modal_h.min(580.0)))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.menu_bg)
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(|_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(header)
            .child(quick_actions)
            .child(section_bar)
            .child(list_box);

        let backdrop_bg = crate::theme::modal_backdrop_color(self.state.theme.mode, p);
        Some(
            div()
                .id("wf-attach-modal-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(backdrop_bg)
                .flex()
                .items_center()
                .justify_center()
                .p(px(20.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, window, cx| {
                        this.handle_close_composer_pickers(cx);
                        let focus_handle = this.composer.read(cx).focus_handle().clone();
                        window.focus(&focus_handle);
                    }),
                )
                .child(crate::motion::with_modal_enter(
                    dialog,
                    "anim-modal-wf-attach-picker",
                )),
        )
    }

    fn render_composer_attach_chip(&self, attach_disabled: bool, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let Some(attach) = self.state.workflows.attach.as_ref() else {
            return div();
        };

        let composer_prompt = self.composer.read(cx).content().to_string();
        let trimmed_prompt = composer_prompt.trim();
        let has_composer_attachments =
            !ready_prompt_attachments(&composer_attachment_items(&self.state)).is_empty();
        let preview = attach.preview_steps(&composer_prompt, has_composer_attachments);
        let preview_line = attach.numbered_preview_line(&composer_prompt, has_composer_attachments);
        let preview_count = preview.len();
        let count_label = if preview_count == 1 {
            "1 step".to_string()
        } else {
            format!("{preview_count} steps")
        };
        let chip_title = attach
            .template_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("Next steps")
            .to_string();
        let show_combine_toggle = attach.should_show_combine_toggle(&composer_prompt);
        let is_append = attach.combine_mode == WorkflowAttachCombineMode::Append;
        let show_quick_queue = trimmed_prompt.is_empty();
        let quick_queue_disabled = attach_disabled
            || self.wf_attach_submit_in_flight
            || self.state.workflows.action_pending;
        let quick_queue_label = if is_active_session_busy_for_workflow(&self.state) {
            "▶ Queue now"
        } else {
            "▶ Run now"
        };
        let chip_btn = |id: &'static str, label: &'static str, active: bool| -> Stateful<Div> {
            if attach_disabled {
                div()
                    .id(id)
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(p.bg_raised)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .flex_shrink_0()
                    .child(label)
            } else {
                header_button(id, label, active, p)
            }
        };

        let mut actions_row = div().flex().flex_wrap().items_center().gap(px(4.0));

        if show_quick_queue {
            actions_row = actions_row.child(
                div()
                    .id("composer-wf-quick-queue")
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if quick_queue_disabled {
                        p.border_hairline
                    } else {
                        crate::theme::status_tint_for_hex(0x3b82f6, 0.55, p)
                    })
                    .bg(if quick_queue_disabled {
                        p.bg_raised
                    } else {
                        crate::theme::status_tint_for_hex(0x2563eb, 0.22, p)
                    })
                    .when(!quick_queue_disabled, |el| {
                        el.hover(|style| {
                            style.bg(crate::theme::status_tint_for_hex(0x2563eb, 0.34, p))
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                this.submit_attach_run(String::new(), window, cx);
                            },
                        ))
                    })
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if quick_queue_disabled {
                        p.text_muted
                    } else {
                        crate::theme::status_ink_for_hex(0x93c5fd, p)
                    })
                    .flex_shrink_0()
                    .child(quick_queue_label),
            );
        }

        actions_row = actions_row
            .child(chip_btn("composer-wf-chip-edit", "Edit steps", false).when(
                !attach_disabled,
                |btn| {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.open_workflow_attach_modal(window, cx);
                    }))
                },
            ))
            .child(
                div()
                    .id("composer-wf-chip-remove")
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .bg(p.bg_hover)
                    .hover(|style| style.bg(p.status_negative_surface))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_secondary)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.workflows.set_attach(None);
                        this.sync_composer_state(cx);
                        cx.notify();
                    }))
                    .child("×"),
            );

        let top_row = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .min_w(px(0.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(crate::theme::status_tint_for_hex(0x3b82f6, 0.333, p))
                            .bg(crate::theme::status_tint_for_hex(0x2563eb, 0.149, p))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                            .child("⛓ Workflow"),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(chip_title),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(format!("· {count_label}")),
                    ),
            )
            .child(actions_row);

        let mut card = div()
            .w_full()
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(crate::theme::status_tint_for_hex(0x3b82f6, 0.333, p))
            .bg(crate::theme::status_tint_for_hex(0x1e3a8a, 0.102, p))
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(top_row);

        if !preview_line.is_empty() {
            card = card.child(
                div()
                    .w_full()
                    .truncate()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(preview_line),
            );
        }

        if show_combine_toggle {
            card =
                card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            chip_btn("composer-wf-mode-append", "Append after request", is_append)
                                .when(!attach_disabled, |btn| {
                                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                                        if let Some(draft) = &mut this.state.workflows.attach {
                                            draft.combine_mode = WorkflowAttachCombineMode::Append;
                                            draft.error = None;
                                            cx.notify();
                                        }
                                    }))
                                }),
                        )
                        .child(
                            chip_btn("composer-wf-mode-vars", "Fill into template", !is_append)
                                .when(!attach_disabled, |btn| {
                                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                                        if let Some(draft) = &mut this.state.workflows.attach {
                                            draft.combine_mode =
                                                WorkflowAttachCombineMode::TemplateVars;
                                            draft.error = None;
                                            cx.notify();
                                        }
                                    }))
                                }),
                        ),
                );
        }

        if let Some(err) = attach.error.as_deref() {
            card = card.child(metadata_error_banner(err, p));
        }

        card
    }

    fn render_skill_picker_popover(
        &self,
        popover_width: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let skills = self.state.active_skills();
        let header = div()
            .px(px(10.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_secondary)
                    .child(format!("Kỹ năng & Lệnh ({})", skills.len())),
            )
            .child(
                div()
                    .id("skill-picker-close-btn")
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_muted)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_close_composer_pickers(cx);
                    }))
                    .child("✕"),
            );

        let mut list_box = div()
            .id("skill-picker-scroll")
            .w_full()
            .max_h(px(220.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.skill_picker_scroll)
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(3.0));

        if skills.is_empty() {
            list_box = list_box.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Chưa tìm thấy kỹ năng nào."),
            );
        } else {
            let highlighted_idx = self.menu_nav_index;
            for (idx, skill) in skills.into_iter().enumerate() {
                let skill_highlighted = highlighted_idx == Some(idx);
                let skill_name = skill.name.clone();
                let mut top_row = div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .font_family("Menlo")
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                            .child(format!("/{}", skill.name)),
                    );

                let source = skill.source.trim();
                if let Some(binding) = skill.model_binding.as_ref()
                    && binding.mode != agent_desk_core::extensions::ExtensionModelMode::Inherit
                {
                    top_row = top_row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(crate::theme::status_tint_for_hex(0x3b82f6, 0.149, p))
                            .text_xs()
                            .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                            .child(crate::extensions_state::format_model_binding_label(binding)),
                    );
                }
                if !source.is_empty() {
                    top_row = top_row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(p.bg_hover)
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(source.to_string()),
                    );
                }

                let mut row = crate::ui_kit::with_menu_focus_highlight(
                    div()
                        .id(("skill-option", idx))
                        .w_full()
                        .min_w(px(0.0))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(Rgba {
                            a: 0.0,
                            ..p.bg_raised
                        })
                        .bg(p.bg_raised)
                        .hover(|style| style.bg(p.bg_hover))
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.handle_select_skill(skill_name.clone(), window, cx);
                        }))
                        .child(top_row),
                    skill_highlighted,
                    p,
                );

                let desc = skill.description.trim();
                if !desc.is_empty() {
                    row = row.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .truncate()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(desc.to_string()),
                    );
                }

                list_box = list_box.child(row);
            }
        }

        div()
            .id("skill-picker-popover")
            .occlude()
            .absolute()
            .bottom(px(36.0))
            .left(px(0.0))
            .w(px(popover_width))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.menu_border)
            .bg(p.menu_bg)
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(|_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(header)
            .child(list_box)
    }

    // ---------- Prompt attachment rendering ----------

    /// Attachment chips strip above the composer input (48×48 thumbs).
    fn render_composer_attachment_strip(&self, cx: &mut Context<Self>) -> Option<Div> {
        let items = composer_attachment_items(&self.state);
        if items.is_empty() {
            return None;
        }
        let workspace_path = composer_workspace_path(&self.state);
        let ws = workspace_path.as_deref();
        let mut wrap = div().w_full().flex().flex_wrap().gap(px(6.0));
        for item in &items {
            wrap = wrap.child(self.render_composer_attachment_chip(item, ws, cx));
        }
        let strip = div().w_full().flex().flex_col().gap(px(4.0)).child(wrap);
        Some(strip)
    }

    /// One composer chip: 48×48 thumbnail (or file icon), name/size or error,
    /// and a remove button.
    fn render_composer_attachment_chip(
        &self,
        item: &ComposerAttachmentItem,
        workspace_path: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let is_error = item.status == ComposerAttachmentStatus::Error;
        let client_id = item.client_id;
        let thumb_path = if !is_error && item.is_image {
            item.attachment
                .as_ref()
                .and_then(|att| self.local_image_path_for(att, workspace_path))
        } else {
            None
        };
        let thumb_name = item.name.clone();
        let chip_name = item.name.clone();
        let size_label = format_attachment_size(item.size_bytes);
        let error_msg = item.error_message.clone();

        let thumb: AnyElement = if let Some(path) = thumb_path {
            let lightbox_path = path.clone();
            let lightbox_name = thumb_name.clone();
            div()
                .id(SharedString::from(format!(
                    "composer-att-thumb-{client_id}"
                )))
                .w(px(48.0))
                .h(px(48.0))
                .flex_shrink_0()
                .rounded(px(6.0))
                .overflow_hidden()
                .border_1()
                .border_color(p.border_strong)
                .cursor_pointer()
                .child(
                    img(path)
                        .w(px(48.0))
                        .h(px(48.0))
                        .object_fit(ObjectFit::Contain),
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.open_image_lightbox(
                        lightbox_path.clone(),
                        lightbox_name.clone(),
                        window,
                        cx,
                    );
                }))
                .into_any_element()
        } else {
            div()
                .w(px(48.0))
                .h(px(48.0))
                .flex_shrink_0()
                .rounded(px(6.0))
                .border_1()
                .border_color(if is_error {
                    p.status_negative_border
                } else {
                    p.border_strong
                })
                .bg(p.bg_raised)
                .flex()
                .items_center()
                .justify_center()
                .text_color(if is_error {
                    crate::theme::status_ink_for_hex(0xf87171, p)
                } else {
                    p.text_muted
                })
                .child(crate::icons::icon(
                    if item.is_image {
                        crate::icons::IconName::Image
                    } else {
                        crate::icons::IconName::Paperclip
                    },
                    if is_error {
                        crate::theme::status_ink_for_hex(0xf87171, p)
                    } else {
                        p.text_muted
                    },
                    px(16.0),
                ))
                .into_any_element()
        };

        let mut name_col = div().flex_1().min_w(px(0.0)).flex().flex_col().gap(px(1.0));
        name_col = name_col.child(
            div()
                .truncate()
                .text_xs()
                .text_color(p.text_secondary)
                .child(chip_name),
        );
        if is_error {
            name_col = name_col.child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xf87171, p))
                    .child(error_msg.unwrap_or_else(|| "Upload failed".to_string())),
            );
        } else if !size_label.is_empty() {
            name_col = name_col.child(div().text_xs().text_color(p.text_muted).child(size_label));
        }

        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .max_w(px(280.0))
            .px(px(6.0))
            .py(px(4.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(if is_error {
                p.status_negative_border
            } else {
                p.border_strong
            })
            .bg(if is_error {
                crate::theme::status_tint_for_hex(0x1c0a0a, 0.16, p)
            } else {
                p.bg_raised
            })
            .child(thumb)
            .child(name_col)
            .child(
                div()
                    .id(SharedString::from(format!("attachment-remove-{client_id}")))
                    .flex_shrink_0()
                    .w(px(20.0))
                    .h(px(20.0))
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(p.text_muted)
                    .hover(|style| style.bg(p.bg_hover).text_color(p.text_primary))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_remove_attachment_chip(client_id, cx);
                    }))
                    .child("×"),
            )
            .into_any_element()
    }

    /// Unified autocomplete popover above the composer for `/`, `@`, `#`, and `$`
    /// (mirrors Go's `PromptMentionPicker.tsx`).
    pub(crate) fn render_prompt_mention_popup(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        use crate::prompt_mention_picker::{
            PromptMentionCategory, PromptMentionFilterTab, PromptMentionItem, PromptMentionTrigger,
        };

        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let query = self.state.prompt_mention_popup.query.as_ref()?;
        let content = self.composer.read(cx).content().to_string();
        let result = self
            .state
            .build_prompt_mention_sections_for_composer(&content);

        let show_filter_tabs =
            query.trigger == PromptMentionTrigger::Slash && result.available_categories.len() >= 2;
        let filter_tab = self.state.prompt_mention_popup.filter_tab;
        let keep_open_for_tab = show_filter_tabs && filter_tab != PromptMentionFilterTab::All;
        let show_files_loading =
            query.trigger == PromptMentionTrigger::At && self.state.attachments.at_mention.loading;

        if result.flat_items.is_empty() && !keep_open_for_tab && !show_files_loading {
            return None;
        }

        let active_agent = self.state.active_composer_agent_type();
        let has_query = !query.query.trim().is_empty();
        let selected_idx = if result.flat_items.is_empty() {
            0
        } else {
            self.state
                .prompt_mention_popup
                .selected_index
                .min(result.flat_items.len().saturating_sub(1))
        };

        let mut box_el = div()
            .id("prompt-mention-popup")
            .mx(px(16.0))
            .mb(px(4.0))
            .max_h(px(280.0))
            .overflow_y_scroll()
            .rounded(px(10.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_raised)
            .flex()
            .flex_col();

        // Filter tabs (`All | Agents | Workflows | Skills`) when triggered via `/`.
        if show_filter_tabs {
            let mut tab_bar = div()
                .w_full()
                .px(px(8.0))
                .py(px(6.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .items_center()
                .gap(px(4.0));

            let mut tabs = vec![PromptMentionFilterTab::All];
            for &cat in &result.available_categories {
                tabs.push(PromptMentionFilterTab::Category(cat));
            }
            for (tab_ix, tab) in tabs.into_iter().enumerate() {
                let is_active = filter_tab == tab;
                let count = match tab {
                    PromptMentionFilterTab::All => result.counts.total(),
                    PromptMentionFilterTab::Category(c) => result.counts.for_category(c),
                };
                let mut tab_btn = div()
                    .id(SharedString::from(format!("prompt-mention-tab-{tab_ix}")))
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded_full()
                    .border_1()
                    .border_color(if is_active {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if is_active {
                        Rgba {
                            a: 0.16,
                            ..p.accent_primary
                        }
                    } else {
                        p.bg_card
                    })
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(if is_active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .cursor_pointer()
                    .hover(|s| s.bg(p.bg_hover))
                    .on_mouse_down(MouseButton::Left, |_e, _w, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.state.prompt_mention_popup.set_filter_tab(tab);
                        cx.notify();
                    }))
                    .child(tab.label());
                if has_query {
                    tab_btn = tab_btn.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_muted)
                            .child(count.to_string()),
                    );
                }
                tab_bar = tab_bar.child(tab_btn);
            }
            box_el = box_el.child(tab_bar);
        }

        let has_file_section = result
            .sections
            .iter()
            .any(|s| s.category == PromptMentionCategory::File);
        let show_section_headers = !result.sections.is_empty()
            && ((query.trigger == PromptMentionTrigger::Slash
                && filter_tab == PromptMentionFilterTab::All)
                || (query.trigger == PromptMentionTrigger::At
                    && (result.sections.len() > 1 || has_file_section || show_files_loading)));

        if result.flat_items.is_empty() {
            if let PromptMentionFilterTab::Category(cat) = filter_tab {
                let msg = if has_query {
                    format!(
                        "No {} matching \"{}\"",
                        cat.empty_noun(),
                        query.query.trim()
                    )
                } else {
                    format!("No {} available", cat.empty_noun())
                };
                box_el = box_el.child(
                    div()
                        .px(px(12.0))
                        .py(px(10.0))
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(msg),
                );
            }
        } else {
            let mut flat_idx = 0usize;
            for section in result.sections {
                if show_section_headers {
                    box_el = box_el.child(
                        div()
                            .px(px(10.0))
                            .pt(px(6.0))
                            .pb(px(2.0))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_muted)
                            .child(section.label),
                    );
                }

                for item in section.items {
                    let ix = flat_idx;
                    flat_idx = flat_idx.saturating_add(1);
                    let selected = ix == selected_idx;

                    let row_bg = if selected {
                        crate::theme::status_tint_for_hex(0x2563eb, 0.20, p)
                    } else {
                        p.bg_raised
                    };

                    let mut row = div()
                        .id(SharedString::from(format!("prompt-mention-item-{ix}")))
                        .px(px(10.0))
                        .py(px(6.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .bg(row_bg)
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_e, _w, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _e, window, cx| {
                            this.state.prompt_mention_popup.selected_index = ix;
                            this.handle_prompt_mention_confirm(window, cx);
                        }));

                    match item {
                        PromptMentionItem::Agent(agent) => {
                            let mut top = div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0));
                            let mut main = div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0));
                            if agent.is_subagent {
                                main = main.child(crate::icons::icon(
                                    crate::icons::IconName::Bot,
                                    crate::theme::status_ink_for_hex(0xd8b4fe, p),
                                    px(14.0),
                                ));
                            } else {
                                main = main.child(crate::icons::agent_logo(
                                    &agent.agent_type,
                                    p.text_primary,
                                    px(14.0),
                                ));
                            }
                            main = main
                                .child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(agent.display_name),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(crate::theme::status_tint_for_hex(
                                            if agent.is_subagent {
                                                0xa855f7
                                            } else {
                                                0x3b82f6
                                            },
                                            0.16,
                                            p,
                                        ))
                                        .font_family("Menlo")
                                        .text_size(px(11.0))
                                        .text_color(crate::theme::status_ink_for_hex(
                                            if agent.is_subagent {
                                                0xd8b4fe
                                            } else {
                                                0x93c5fd
                                            },
                                            p,
                                        ))
                                        .child(agent.handle),
                                );

                            let mut meta = div().flex_shrink_0().flex().items_center().gap(px(4.0));
                            if agent.is_subagent {
                                meta = meta.child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(crate::theme::status_tint_for_hex(0xa855f7, 0.16, p))
                                        .text_size(px(10.5))
                                        .text_color(crate::theme::status_ink_for_hex(0xd8b4fe, p))
                                        .child("Subagent"),
                                );
                                if agent.read_only {
                                    meta = meta.child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(crate::theme::status_tint_for_hex(
                                                0x3b82f6, 0.14, p,
                                            ))
                                            .text_size(px(10.5))
                                            .text_color(crate::theme::status_ink_for_hex(
                                                0x93c5fd, p,
                                            ))
                                            .child("Read-only"),
                                    );
                                }
                                if let Some(badge) = agent.model_badge {
                                    meta = meta.child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(p.bg_hover)
                                            .text_size(px(10.5))
                                            .text_color(p.text_secondary)
                                            .child(badge),
                                    );
                                }
                            } else if agent.agent_type == active_agent {
                                meta = meta.child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(crate::theme::status_tint_for_hex(0x10b981, 0.16, p))
                                        .text_size(px(10.5))
                                        .text_color(crate::theme::status_ink_for_hex(0x6ee7b7, p))
                                        .child("Active"),
                                );
                            }
                            top = top.child(main).child(meta);
                            row = row.child(top);
                            if let Some(desc) = agent.subagent_description {
                                row = row.child(
                                    div()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(desc),
                                );
                            }
                        }
                        PromptMentionItem::Workflow(wf) => {
                            let step_label = if wf.step_count == 1 {
                                "1 step".to_string()
                            } else {
                                format!("{} steps", wf.step_count)
                            };
                            let top = div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(crate::icons::icon(
                                            crate::icons::IconName::Workflow,
                                            p.accent_primary,
                                            px(13.0),
                                        ))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.text_primary)
                                                .child(wf.name),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(10.5))
                                        .text_color(p.text_muted)
                                        .child(step_label),
                                );
                            row = row.child(top);
                            if !wf.step_summary.is_empty() {
                                row = row.child(
                                    div()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(wf.step_summary),
                                );
                            }
                        }
                        PromptMentionItem::Script(script) => {
                            let scope_label = if script.is_global {
                                "Global"
                            } else {
                                "Project"
                            };
                            let top = div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(crate::icons::icon(
                                            crate::icons::IconName::Terminal,
                                            p.accent_primary,
                                            px(13.0),
                                        ))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.text_primary)
                                                .child(script.name),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(10.5))
                                        .text_color(p.text_muted)
                                        .child(format!("{scope_label} · 0-token")),
                                );
                            row = row.child(top).child(
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(script.command),
                            );
                        }
                        PromptMentionItem::Skill(skill) => {
                            let amber_ink = crate::theme::status_ink_for_hex(0xfcd34d, p);
                            let mut top = div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(crate::icons::icon(
                                            crate::icons::IconName::Command,
                                            amber_ink,
                                            px(13.0),
                                        ))
                                        .child(
                                            div()
                                                .truncate()
                                                .font_family("Menlo")
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(amber_ink)
                                                .child(skill.formatted_token),
                                        ),
                                );
                            let mut meta = div().flex_shrink_0().flex().items_center().gap(px(4.0));
                            if let Some(label) = skill.binding_label {
                                meta = meta.child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(crate::theme::status_tint_for_hex(0x3b82f6, 0.16, p))
                                        .text_size(px(10.5))
                                        .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                                        .child(label),
                                );
                            }
                            if !skill.source.is_empty() {
                                meta = meta.child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(p.bg_hover)
                                        .text_size(px(10.5))
                                        .text_color(p.text_muted)
                                        .child(skill.source),
                                );
                            }
                            top = top.child(meta);
                            row = row.child(top);
                            if !skill.description.is_empty() {
                                row = row.child(
                                    div()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(skill.description),
                                );
                            }
                        }
                        PromptMentionItem::File(entry) => {
                            let icon_name = if entry.is_image {
                                crate::icons::IconName::Image
                            } else {
                                crate::icons::IconName::Code
                            };
                            let top = div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(crate::icons::icon(
                                            icon_name,
                                            p.text_muted,
                                            px(13.0),
                                        ))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .text_color(if selected {
                                                    crate::theme::status_ink_for_hex(0xbfdbfe, p)
                                                } else {
                                                    p.text_primary
                                                })
                                                .child(entry.name),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .max_w(px(260.0))
                                        .truncate()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(entry.rel_path),
                                );
                            row = row.child(top);
                        }
                    }

                    box_el = box_el.child(row);
                }

                if section.category == PromptMentionCategory::File && show_files_loading {
                    box_el = box_el.child(
                        div()
                            .px(px(10.0))
                            .py(px(6.0))
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Searching project files…"),
                    );
                }
            }
        }

        if show_files_loading && !has_file_section {
            box_el = box_el
                .child(
                    div()
                        .px(px(10.0))
                        .pt(px(6.0))
                        .pb(px(2.0))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_muted)
                        .child("Files"),
                )
                .child(
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Searching project files…"),
                );
        }

        Some(box_el)
    }

    pub(crate) fn render_composer_bar(
        &self,
        available_chat_width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let composer_focused = self.composer.read(cx).focus_handle().is_focused(window);
        let tinted = |color: Rgba, alpha: f32| Rgba { a: alpha, ..color };
        let eligibility = self.state.composer_eligibility();
        let editable = eligibility.is_editable();
        let active_local_turn = self.state.new_session_draft.is_none()
            && self
                .state
                .selected_session_id
                .as_deref()
                .is_some_and(|id| self.state.is_local_turn_active(id));

        let active_agent = self.state.active_composer_agent_type();
        let is_cline_target = agent_model_locked(&active_agent);
        let default_label = agent_default_model_label(&active_agent);
        let model_label = if is_cline_target {
            if self.state.new_session_draft.is_some() {
                default_label
            } else {
                self.state
                    .active_session()
                    .map(|sess| sess.model.trim().to_string())
                    .filter(|model| !model.is_empty())
                    .unwrap_or(default_label)
            }
        } else {
            self.state.model_display_label_for_agent(
                &active_agent,
                self.state.effective_model_for_active().as_deref(),
            )
        };
        let header_popover_visible = self.state.new_session_draft.is_none()
            && !matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. })
            && self.state.active_session().is_some()
            && self.state.active_header_popover != ActiveHeaderPopover::None;
        // Composer popovers render in GPUI's deferred pass so they paint above
        // `composer_card`'s border (and escape split-pane borders/clipping).
        // Suppress them whenever a modal, lightbox, or root overlay is active.
        let allow_composer_popovers = should_render_composer_popovers(
            self.state.active_modal != ActiveModal::None,
            self.state.image_lightbox.is_some(),
            self.sidebar_popover.is_some() || self.inbox_view_switcher_open,
            self.session_context_menu.is_some() || self.session_lifecycle_popover.is_some(),
            header_popover_visible,
        );

        let model_open = editable && !is_cline_target && self.state.model_picker_open;
        let skill_open = editable && self.state.skill_picker_open;
        let attach_disabled = is_workflow_attach_disabled(&self.state);
        let attach_open = !attach_disabled && self.state.workflows.attach_popover_open;
        let has_attach = self.state.workflows.attach.is_some();
        let chip_hover = p.bg_hover;

        // Go-style compact `+` button + upward menu popover.
        let plus_open = editable && self.composer_plus_menu_open;
        let plus_active = plus_open || skill_open || attach_open || has_attach;
        let plus_idle_bg = if plus_active {
            tinted(p.accent_primary, 0.16)
        } else {
            p.bg_raised
        };
        let plus_hover_bg = if plus_active {
            tinted(p.accent_primary, 0.24)
        } else {
            chip_hover
        };
        let plus_btn = div()
            .id("composer-plus-menu-btn")
            .w(px(28.0))
            .h(px(28.0))
            .rounded_full()
            .border_1()
            .border_color(if plus_active {
                p.accent_primary
            } else {
                p.border_hairline
            })
            .bg(plus_idle_bg)
            .when(editable, |el| {
                el.hover(move |style| style.bg(plus_hover_bg))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _event, window, cx| {
                        let next = !this.composer_plus_menu_open;
                        this.state.close_composer_pickers();
                        this.clear_model_search_input(cx);
                        this.composer_thread_menu_open = false;
                        this.composer_draft_project_menu_open = false;
                        this.menu_nav_index = None;
                        this.composer_plus_menu_open = next;
                        if next {
                            window.focus(&this.focus_handle);
                        }
                        cx.notify();
                    }))
            })
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .child(crate::icons::icon(
                crate::icons::IconName::Plus,
                if !editable {
                    p.text_muted
                } else if plus_active {
                    p.text_primary
                } else {
                    p.text_secondary
                },
                px(15.0),
            ));

        let plus_wrap = div()
            .relative()
            .flex_shrink_0()
            .child(plus_btn)
            .when(plus_open && allow_composer_popovers, |el| {
                use crate::icons::IconName;
                use crate::ui_kit::{menu_divider, menu_item_row};

                let file_disabled = false;
                let mention_disabled = false;
                let plus_hi = self.menu_nav_index;
                let menu = div()
                    .id("composer-plus-menu-popover")
                    .occlude()
                    .absolute()
                    .bottom(px(36.0))
                    .left(px(0.0))
                    .w(px(248.0))
                    .p(px(5.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(p.menu_border)
                    .bg(p.menu_bg)
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(|_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "composer-menu-attach-file",
                                Some(IconName::Paperclip),
                                if file_disabled {
                                    "Attach file (unavailable)"
                                } else {
                                    "Attach file or image"
                                },
                                false,
                                false,
                                false,
                                p,
                            ),
                            plus_hi == Some(0),
                            p,
                        )
                        .when(!file_disabled, |row| {
                            row.on_click(cx.listener(|this, _event, window, cx| {
                                this.composer_plus_menu_open = false;
                                this.menu_nav_index = None;
                                this.handle_pick_attachment_files(window, cx);
                            }))
                        })
                        .when(file_disabled, |row| row.opacity(0.45)),
                    )
                    .child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "composer-menu-reference-file",
                                Some(IconName::Search),
                                if mention_disabled {
                                    "Reference file (@ unavailable)"
                                } else {
                                    "Reference project file (@)"
                                },
                                false,
                                false,
                                false,
                                p,
                            ),
                            plus_hi == Some(1),
                            p,
                        )
                        .when(!mention_disabled, |row| {
                            row.on_click(cx.listener(|this, _event, window, cx| {
                                this.composer_plus_menu_open = false;
                                this.menu_nav_index = None;
                                this.handle_insert_at_mention_trigger(window, cx);
                            }))
                        })
                        .when(mention_disabled, |row| row.opacity(0.45)),
                    )
                    .child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "composer-menu-skill",
                                Some(IconName::Command),
                                "Insert Skill (/)",
                                false,
                                skill_open,
                                false,
                                p,
                            ),
                            plus_hi == Some(2),
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                this.composer_plus_menu_open = false;
                                this.menu_nav_index = None;
                                this.handle_toggle_skill_picker(window, cx);
                            },
                        )),
                    )
                    .child(menu_divider(p))
                    .child(
                        crate::ui_kit::with_menu_focus_highlight(
                            menu_item_row(
                                "composer-menu-workflow",
                                Some(IconName::Layers),
                                if has_attach {
                                    "Chain steps (attached)"
                                } else {
                                    "Chain steps / Workflow"
                                },
                                false,
                                has_attach,
                                false,
                                p,
                            ),
                            !attach_disabled && plus_hi == Some(3),
                            p,
                        )
                        .when(!attach_disabled, |row| {
                            row.on_click(cx.listener(|this, _event, window, cx| {
                                this.composer_plus_menu_open = false;
                                this.menu_nav_index = None;
                                this.handle_toggle_workflow_attach_popover(window, cx);
                            }))
                        })
                        .when(attach_disabled, |row| row.opacity(0.45)),
                    );
                el.child(deferred(menu))
            })
            .when(skill_open && !plus_open && allow_composer_popovers, |el| {
                let w = clamp_composer_popover_width(360.0, 0.0, available_chat_width);
                el.child(deferred(self.render_skill_picker_popover(w, cx)))
            });

        // Go-style single compact `Agent · Model ▾` capsule pill.
        let is_plain_draft = self.state.new_session_draft.as_ref().is_some_and(|draft| {
            draft.parent_session_id.is_none() && draft.branch_source.is_none()
        });
        let show_agent_segment = is_plain_draft
            || (self.state.new_session_draft.is_none() && self.state.active_session().is_some());
        let is_handoff = self.state.new_session_draft.is_none()
            && self
                .state
                .active_session()
                .is_some_and(|sess| active_agent != sess.agent_type);
        let model_picker_open_any =
            editable && ((show_agent_segment && self.state.agent_picker_open) || model_open);
        let pill_border = if is_handoff {
            p.accent_amber_border
        } else if model_picker_open_any {
            p.accent_primary
        } else {
            p.border_hairline
        };
        let pill_bg = if is_handoff {
            p.accent_amber_surface
        } else if model_picker_open_any {
            tinted(p.accent_primary, 0.12)
        } else {
            p.bg_raised
        };

        let agent_model_pill = div()
            .id("composer-agent-model-pill")
            .max_w(px(320.0))
            .h(px(28.0))
            .px(px(8.0))
            .rounded_full()
            .border_1()
            .border_color(pill_border)
            .bg(pill_bg)
            .when(editable, |el| {
                el.hover(move |style| style.bg(chip_hover))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        if show_agent_segment {
                            this.handle_toggle_agent_picker(window, cx);
                        } else {
                            this.handle_toggle_model_picker(window, cx);
                        }
                    }))
            })
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .min_w(px(0.0))
            .child(crate::icons::agent_logo(
                &active_agent,
                if !editable {
                    p.text_muted
                } else if is_handoff || model_picker_open_any {
                    p.accent_amber_ink
                } else {
                    p.text_primary
                },
                px(14.0),
            ))
            .child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(if !editable {
                        p.text_muted
                    } else if model_picker_open_any {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .child(model_label),
            )
            .when(editable, |el| {
                el.child(
                    crate::icons::icon(crate::icons::IconName::ChevronDown, p.text_muted, px(11.0))
                        .flex_shrink_0(),
                )
            });

        let agent_model_wrap = div()
            .relative()
            .min_w(px(0.0))
            .max_w(px(320.0))
            .child(agent_model_pill)
            .when(model_picker_open_any && allow_composer_popovers, |el| {
                let w = clamp_composer_popover_width(320.0, 34.0, available_chat_width);
                el.child(deferred(self.render_unified_agent_model_popover(
                    show_agent_segment,
                    w,
                    cx,
                )))
            });

        let toolbar_row = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(6.0))
            .min_w(px(0.0))
            .child(plus_wrap)
            .child(agent_model_wrap);

        let composer_content = self.composer.read(cx).content().to_string();
        let has_composer_text = !composer_content.trim().is_empty();
        let has_composer_attachments = !composer_attachment_items(&self.state).is_empty();
        let has_pending_quote = self.state.active_pending_quote().is_some();
        let has_draft =
            has_composer_text || has_attach || has_composer_attachments || has_pending_quote;
        let is_waiting_permission = self.state.new_session_draft.is_none()
            && self.state.active_session().is_some_and(|s| {
                self.state.effective_session_status(s) == SessionStatus::WaitingPermission
            });
        let attach_send_enabled = composer_attach_send_enabled(
            eligibility,
            !attach_disabled,
            self.state.workflows.offline_unavailable,
            self.wf_attach_submit_in_flight || self.state.workflows.action_pending,
        );
        let action_layout = resolve_composer_action_layout(
            eligibility,
            active_local_turn,
            is_waiting_permission,
            has_draft,
            has_attach,
            attach_send_enabled,
        );
        let send_hover = p.btn_primary_hover;
        let send_btn = |enabled: bool, dimmed: bool| -> AnyElement {
            if enabled {
                div()
                    .id("composer-send-btn")
                    .w(px(32.0))
                    .h(px(32.0))
                    .rounded_full()
                    .bg(p.btn_primary_bg)
                    .when(dimmed, |el| el.opacity(0.38))
                    .when(!dimmed, |el| {
                        el.hover(move |style| style.bg(send_hover)).cursor_pointer()
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.handle_submit_from_button(window, cx);
                    }))
                    .child(crate::icons::icon(
                        crate::icons::IconName::ArrowUp,
                        p.btn_primary_ink,
                        px(15.0),
                    ))
                    .into_any_element()
            } else {
                div()
                    .id("composer-send-btn-disabled")
                    .w(px(32.0))
                    .h(px(32.0))
                    .rounded_full()
                    .bg(p.bg_hover)
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(crate::icons::icon(
                        crate::icons::IconName::ArrowUp,
                        p.text_muted,
                        px(15.0),
                    ))
                    .into_any_element()
            }
        };
        let stop_btn = |variant: ComposerStopButtonVariant| -> AnyElement {
            let (bg, border, icon_color, ring_color) = match variant {
                ComposerStopButtonVariant::Primary => (
                    tinted(p.accent_primary, 0.14),
                    tinted(p.accent_primary, 0.28),
                    p.accent_primary,
                    Some(p.accent_primary),
                ),
                ComposerStopButtonVariant::Secondary => (
                    tinted(p.accent_primary, 0.08),
                    tinted(p.accent_primary, 0.24),
                    tinted(p.accent_primary, 0.80),
                    Some(tinted(p.accent_primary, 0.65)),
                ),
                ComposerStopButtonVariant::Warn => (
                    p.accent_amber_surface,
                    p.accent_amber_border,
                    p.accent_amber_ink,
                    None,
                ),
            };
            let neg_surface = p.status_negative_surface;
            let neg_border = p.status_negative_border;
            let neg_ink = p.status_negative_ink;
            let group_id = gpui::SharedString::from("composer-stop-btn-group");

            div()
                .id("composer-stop-btn")
                .group(group_id.clone())
                .relative()
                .w(px(32.0))
                .h(px(32.0))
                .rounded_full()
                .border_1()
                .border_color(border)
                .bg(bg)
                .hover(move |style| style.bg(neg_surface).border_color(neg_border))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_cancel_active_turn(cx);
                }))
                .when_some(ring_color, |el, rc| {
                    el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .group_hover(group_id.clone(), |s| s.opacity(0.0))
                            .child(
                                crate::icons::icon(
                                    crate::icons::IconName::StopRingSpinner,
                                    rc,
                                    px(32.0),
                                )
                                .with_animation(
                                    "composer-stop-ring-spin",
                                    crate::motion::composer_stop_spin_animation(),
                                    |svg, delta| {
                                        svg.with_transformation(gpui::Transformation::rotate(
                                            gpui::radians(crate::motion::spinner_rotation_radians(
                                                delta,
                                            )),
                                        ))
                                    },
                                ),
                            ),
                    )
                })
                .child(
                    crate::icons::icon(crate::icons::IconName::Square, icon_color, px(11.0))
                        .group_hover(group_id, move |s| s.text_color(neg_ink)),
                )
                .into_any_element()
        };

        let action_btn: AnyElement = match (action_layout.stop_variant, action_layout.show_send) {
            (Some(variant), true) => div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .flex_shrink_0()
                .child(stop_btn(variant))
                .child(send_btn(action_layout.send_enabled, false))
                .into_any_element(),
            (Some(variant), false) => stop_btn(variant),
            (None, _) => send_btn(action_layout.send_enabled, action_layout.send_dimmed),
        };

        // Go-style outer wrapper: generous horizontal margin, no heavy edge-to-edge top border.
        let mut bar = div()
            .w_full()
            .flex_shrink_0()
            .px(px(20.0))
            .pt(px(6.0))
            .pb(px(14.0))
            .bg(p.bg_session_detail)
            .flex()
            .flex_col()
            .gap(px(7.0));

        if let Some(draft) = self.state.new_session_draft.as_ref()
            && let Some(branch) = draft.branch_source.as_ref()
        {
            let (badge_text, detail_text, cancel_text, cancel_id) = (
                "Branch",
                format!(
                    "From \"{}\" (step #{}, {} messages) — {}",
                    branch.session_title,
                    branch.step_index,
                    branch.snapshot_count,
                    branch.preview_snippet
                ),
                "Cancel branch",
                "composer-cancel-branch-btn",
            );

            let mut cancel_btn = div()
                .id(cancel_id)
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(p.border_hairline)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM);
            if draft.submitting {
                cancel_btn = cancel_btn
                    .bg(p.bg_card)
                    .text_color(p.text_muted)
                    .child(cancel_text);
            } else {
                cancel_btn = cancel_btn
                    .bg(p.bg_raised)
                    .hover(move |style| style.bg(chip_hover))
                    .cursor_pointer()
                    .text_color(p.text_secondary)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_cancel_new_session_draft(cx);
                    }))
                    .child(cancel_text);
            }

            bar = bar.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(tinted(p.diff_renamed_ink, 0.35))
                    .bg(tinted(p.diff_renamed_ink, 0.10))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(tinted(p.diff_renamed_ink, 0.45))
                                    .bg(tinted(p.diff_renamed_ink, 0.16))
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.diff_renamed_ink)
                                    .child(badge_text),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(p.diff_renamed_ink)
                                    .child(detail_text),
                            ),
                    )
                    .child(cancel_btn),
            );
        }

        if let Some(quote_bar) = self.render_quote_reply_bar(cx) {
            bar = bar.child(quote_bar);
        }
        if let Some(ext_pills) = self.render_ext_composer_pills(cx) {
            bar = bar.child(div().w_full().text_color(p.text_primary).child(ext_pills));
        }

        // Unified Go-style composer card: borderless textarea on top, tools + send footer inside.
        let show_send_hint = should_show_composer_send_hint(
            editable && !active_local_turn && eligibility == ComposerEligibility::Enabled,
            available_chat_width,
        );
        let composer_footer = div()
            .w_full()
            .px(px(10.0))
            .pt(px(4.0))
            .pb(px(8.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .child(toolbar_row),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .when(show_send_hint, |el| {
                        el.child(
                            div()
                                .whitespace_nowrap()
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child("Enter to send · ⇧Enter for newline"),
                        )
                    })
                    .when(
                        (self.state.voice.settings.enabled && self.state.voice.stt_supported)
                            || self.state.voice.speaking,
                        |el| {
                            let origin = if self.state.new_session_draft.is_some() {
                                crate::voice_state::VoiceSttOrigin::NewSession
                            } else {
                                crate::voice_state::VoiceSttOrigin::Chat
                            };
                            el.child(self.render_voice_mic_button(
                                "composer-voice-mic-btn",
                                origin,
                                None,
                                30.0,
                                p,
                                cx,
                            ))
                        },
                    )
                    .child(action_btn),
            );

        let mut composer_card = div()
            .w_full()
            .rounded(px(14.0))
            .border_1()
            .border_color(if composer_focused {
                p.focus_ring
            } else {
                p.border_strong
            })
            .bg(p.bg_card)
            .flex()
            .flex_col();

        let mut has_top_mention_bar = false;
        if let Some(skill_bar) = self.render_composer_skill_chip_bar(&active_agent, editable, p, cx)
        {
            composer_card = composer_card.child(skill_bar);
            has_top_mention_bar = true;
        }
        if let Some(mention_bar) = self.render_composer_agent_mention_preview_bar(
            &active_agent,
            editable,
            !has_top_mention_bar,
            p,
            cx,
        ) {
            composer_card = composer_card.child(mention_bar);
        }

        if let Some(strip) = self.render_composer_attachment_strip(cx) {
            composer_card = composer_card.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .pt(px(8.0))
                    .text_color(p.text_primary)
                    .child(strip),
            );
        }
        if self.state.workflows.attach.is_some() {
            composer_card = composer_card.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .pt(px(8.0))
                    .text_color(p.text_primary)
                    .child(self.render_composer_attach_chip(attach_disabled, cx)),
            );
        }

        composer_card =
            composer_card.child(div().w_full().min_w(px(0.0)).child(self.composer.clone()));
        composer_card = composer_card.child(composer_footer);

        // Go-style compact Project + Sub-session (`ChatThreadBar`) context strip above the card.
        let context_strip: Option<Div> = if let Some(draft) = self.state.new_session_draft.as_ref()
        {
            use crate::ui_kit::menu_item_row;

            let proj_label = if draft.project_name.trim().is_empty() {
                "Select project".to_string()
            } else {
                draft.project_name.trim().to_string()
            };
            let selectable_projects = self.state.selectable_draft_projects();
            let can_pick_project = !draft.submitting
                && draft.parent_session_id.is_none()
                && draft.branch_source.is_none()
                && !selectable_projects.is_empty();
            let menu_open = can_pick_project && self.composer_draft_project_menu_open;
            let current_ws = draft.workspace_path.trim().to_string();

            let pill_btn = div()
                .id("composer-draft-project-pill")
                .h(px(24.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(if menu_open {
                    p.accent_primary
                } else {
                    p.border_hairline
                })
                .bg(if menu_open {
                    tinted(p.accent_primary, 0.16)
                } else {
                    p.bg_raised
                })
                .when(can_pick_project, |el| {
                    el.hover(move |s| s.bg(chip_hover))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.composer_plus_menu_open = false;
                            this.composer_thread_menu_open = false;
                            this.state.close_composer_pickers();
                            this.clear_model_search_input(cx);
                            this.menu_nav_index = None;
                            this.composer_draft_project_menu_open =
                                !this.composer_draft_project_menu_open;
                            if this.composer_draft_project_menu_open {
                                window.focus(&this.focus_handle);
                            }
                            cx.notify();
                        }))
                })
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if draft.project_name.trim().is_empty() {
                    p.text_muted
                } else {
                    p.text_secondary
                })
                .child(crate::icons::icon(
                    crate::icons::IconName::Folder,
                    p.text_muted,
                    px(12.0),
                ))
                .child(div().max_w(px(180.0)).truncate().child(proj_label))
                .when(can_pick_project, |el| {
                    el.child(crate::icons::icon(
                        crate::icons::IconName::ChevronDown,
                        p.text_muted,
                        px(11.0),
                    ))
                });

            let pill_wrap = div().relative().flex_shrink_0().child(pill_btn).when(
                menu_open && allow_composer_popovers,
                |el| {
                    let mut list = div()
                        .id("composer-draft-project-popover-scroll")
                        .max_h(px(220.0))
                        .overflow_y_scroll()
                        .overflow_x_hidden()
                        .track_scroll(&self.draft_project_scroll)
                        .flex()
                        .flex_col()
                        .gap(px(2.0));
                    let draft_proj_hi = self.menu_nav_index;
                    for (idx, (name, ws_path)) in selectable_projects.into_iter().enumerate() {
                        let is_current = ws_path.trim() == current_ws;
                        let pick_name = name.clone();
                        let pick_ws = ws_path.clone();
                        list = list.child(
                            crate::ui_kit::with_menu_focus_highlight(
                                menu_item_row(
                                    ("composer-draft-project-opt", idx),
                                    Some(crate::icons::IconName::Folder),
                                    name,
                                    false,
                                    is_current,
                                    is_current,
                                    p,
                                ),
                                draft_proj_hi == Some(idx),
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    this.composer_draft_project_menu_open = false;
                                    this.menu_nav_index = None;
                                    if this
                                        .state
                                        .set_draft_project(pick_name.clone(), pick_ws.clone())
                                    {
                                        this.sync_composer_state(cx);
                                        this.request_skills_discovery(cx);
                                    }
                                    let handle = this.composer.read(cx).focus_handle().clone();
                                    window.focus(&handle);
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    el.child(deferred(
                        div()
                            .id("composer-draft-project-popover")
                            .occlude()
                            .absolute()
                            .bottom(px(30.0))
                            .left(px(0.0))
                            .w(px(248.0))
                            .p(px(5.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(p.menu_border)
                            .bg(p.menu_bg)
                            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(|_event, _window, cx| {
                                cx.stop_propagation();
                            })
                            .child(list),
                    ))
                },
            );

            let group_pill = if draft.branch_source.is_none()
                && draft.parent_session_id.is_none()
                && draft.group_id.is_some()
            {
                let group_label = draft.group_name.as_deref().unwrap_or("Group").to_string();
                let can_clear = !draft.submitting;
                let clear_btn = div()
                    .id("composer-draft-group-clear-btn")
                    .w(px(16.0))
                    .h(px(16.0))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(can_clear, |el| {
                        el.hover(move |s| s.bg(chip_hover))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                if this.state.clear_draft_group() {
                                    cx.notify();
                                }
                            }))
                    })
                    .child(crate::icons::icon(
                        crate::icons::IconName::X,
                        p.text_muted,
                        px(10.0),
                    ));
                Some(
                    div()
                        .id("composer-draft-group-pill")
                        .h(px(24.0))
                        .pl(px(8.0))
                        .pr(px(4.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(crate::icons::icon(
                            crate::icons::IconName::Layers,
                            p.text_secondary,
                            px(12.0),
                        ))
                        .child(
                            div()
                                .max_w(px(180.0))
                                .truncate()
                                .child(format!("Group: {group_label}")),
                        )
                        .child(clear_btn),
                )
            } else {
                None
            };

            Some(
                div()
                    .w_full()
                    .max_w(px(860.0))
                    .mx_auto()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(pill_wrap)
                    .when_some(group_pill, |el, pill| el.child(pill)),
            )
        } else if let Some(sess) = self.state.active_session() {
            use crate::icons::IconName;
            use crate::ui_kit::{menu_divider, menu_item_row};

            let proj_empty = sess.project_name.trim().is_empty();
            let proj_label = if proj_empty {
                "Select project".to_string()
            } else {
                sess.project_name.trim().to_string()
            };
            let move_sid = sess.id.clone();
            let is_locked = eligibility == ComposerEligibility::DisabledWorkflowLocked;
            let project_pill = div()
                .id("composer-project-pill")
                .h(px(24.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_raised)
                .when(!is_locked, |el| {
                    el.hover(move |s| s.bg(chip_hover))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.composer_thread_menu_open = false;
                            this.open_move_project_modal(move_sid.clone(), window, cx);
                        }))
                })
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if proj_empty {
                    p.text_muted
                } else {
                    p.text_secondary
                })
                .child(crate::icons::icon(IconName::Folder, p.text_muted, px(12.0)))
                .child(div().max_w(px(180.0)).truncate().child(proj_label))
                .child(crate::icons::icon(
                    IconName::ChevronDown,
                    p.text_muted,
                    px(11.0),
                ));

            let is_child = !sess.parent_session_id.trim().is_empty();
            let parent_id = sess.parent_session_id.trim().to_string();
            let thread_sessions: Vec<Session> = if is_child {
                self.state
                    .child_sessions_of(&parent_id)
                    .into_iter()
                    .cloned()
                    .collect()
            } else {
                self.state
                    .child_sessions_of(&sess.id)
                    .into_iter()
                    .cloned()
                    .collect()
            };
            let current_sibling_idx = thread_sessions
                .iter()
                .position(|s| s.id == sess.id)
                .map(|i| i.saturating_add(1))
                .unwrap_or(1);
            let sub_count = thread_sessions.len();
            let has_active_sub = thread_sessions.iter().any(|s| {
                s.id != sess.id
                    && matches!(
                        self.state.effective_session_status(s),
                        SessionStatus::Running | SessionStatus::WaitingPermission
                    )
            });
            let has_waiting_sub = thread_sessions.iter().any(|s| {
                s.id != sess.id
                    && self.state.effective_session_status(s) == SessionStatus::WaitingPermission
            });

            let thread_label = if is_child && sub_count > 1 {
                format!("{current_sibling_idx}/{sub_count} sub")
            } else if is_child {
                "Sub-session".to_string()
            } else if sub_count > 0 {
                format!("{sub_count} sub")
            } else {
                "Sub-session".to_string()
            };

            let thread_open = self.composer_thread_menu_open;
            let thread_active = thread_open || sub_count > 0 || is_child;
            let can_create_sub = sess.agent_type == AgentType::Antigravity
                && (!sess.workspace_path.trim().is_empty()
                    || agent_desk_core::metadata::resolve_root_session_id(
                        &self.state.snapshot.sessions,
                        &sess.id,
                    )
                    .and_then(|rid| self.state.snapshot.sessions.iter().find(|c| c.id == rid))
                    .is_some_and(|root| !root.workspace_path.trim().is_empty()));

            let sub_target_sid = if is_child {
                parent_id.clone()
            } else {
                sess.id.clone()
            };
            let detach_sid = sess.id.clone();
            let attach_sid = sess.id.clone();
            let can_attach = !is_child && self.state.can_attach_parent(&sess.id);

            let thread_pill_btn =
                div()
                    .id("composer-thread-pill")
                    .h(px(24.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if thread_open {
                        p.accent_primary
                    } else if thread_active {
                        p.border_strong
                    } else {
                        p.border_hairline
                    })
                    .bg(if thread_open {
                        tinted(p.accent_primary, 0.16)
                    } else {
                        p.bg_raised
                    })
                    .hover(move |s| s.bg(chip_hover))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if thread_active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.composer_plus_menu_open = false;
                        this.composer_draft_project_menu_open = false;
                        this.state.close_composer_pickers();
                        this.clear_model_search_input(cx);
                        this.menu_nav_index = None;
                        this.composer_thread_menu_open = !this.composer_thread_menu_open;
                        if this.composer_thread_menu_open {
                            window.focus(&this.focus_handle);
                        }
                        cx.notify();
                    }))
                    .child(crate::icons::icon(
                        IconName::GitBranch,
                        if thread_active {
                            p.accent_primary
                        } else {
                            p.text_muted
                        },
                        px(12.0),
                    ))
                    .when(has_active_sub, |el| {
                        el.child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(
                            if has_waiting_sub {
                                p.accent_amber
                            } else {
                                p.status_positive
                            },
                        ))
                    })
                    .child(thread_label)
                    .child(crate::icons::icon(
                        IconName::ChevronDown,
                        p.text_muted,
                        px(11.0),
                    ));

            let thread_wrap = div()
                .relative()
                .flex_shrink_0()
                .child(thread_pill_btn)
                .when(thread_open && allow_composer_popovers, |el| {
                    let mut menu = div()
                        .id("composer-thread-popover")
                        .occlude()
                        .absolute()
                        .bottom(px(30.0))
                        .left(px(0.0))
                        .w(px(268.0))
                        .p(px(5.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(p.menu_border)
                        .bg(p.menu_bg)
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_event, _window, cx| {
                            cx.stop_propagation();
                        });

                    let thread_hi = self.menu_nav_index;
                    let mut thread_row_idx = 0usize;

                    if is_child {
                        let row_ix = thread_row_idx;
                        thread_row_idx = thread_row_idx.saturating_add(1);
                        let parent_title = self
                            .state
                            .snapshot
                            .sessions
                            .iter()
                            .find(|c| c.id == parent_id)
                            .map(|par| {
                                if par.title.trim().is_empty() {
                                    par.id.clone()
                                } else {
                                    par.title.clone()
                                }
                            })
                            .unwrap_or_else(|| parent_id.clone());
                        let open_pid = parent_id.clone();
                        menu = menu
                            .child(
                                crate::ui_kit::with_menu_focus_highlight(
                                    menu_item_row(
                                        "composer-thread-open-parent",
                                        Some(IconName::ArrowLeft),
                                        format!("Parent: {}", truncate_chars(&parent_title, 22)),
                                        false,
                                        false,
                                        false,
                                        p,
                                    ),
                                    thread_hi == Some(row_ix),
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        let pid = open_pid.clone();
                                        this.composer_thread_menu_open = false;
                                        this.menu_nav_index = None;
                                        this.update_selection_and_notify(cx, move |state| {
                                            state.select_session_from_spotlight(&pid);
                                        });
                                    },
                                )),
                            )
                            .child(menu_divider(p));
                    }

                    if !thread_sessions.is_empty() {
                        for (idx, sub) in thread_sessions.iter().enumerate() {
                            let row_ix = thread_row_idx;
                            thread_row_idx = thread_row_idx.saturating_add(1);
                            let is_current = sub.id == sess.id;
                            let target_sid = sub.id.clone();
                            let sub_title = if sub.title.trim().is_empty() {
                                sub.id.clone()
                            } else {
                                sub.title.clone()
                            };
                            menu = menu.child(
                                crate::ui_kit::with_menu_focus_highlight(
                                    menu_item_row(
                                        SharedString::from(format!("composer-thread-item-{idx}")),
                                        Some(IconName::GitBranch),
                                        truncate_chars(&sub_title, 26),
                                        false,
                                        is_current,
                                        is_current,
                                        p,
                                    ),
                                    thread_hi == Some(row_ix),
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        let sid = target_sid.clone();
                                        this.composer_thread_menu_open = false;
                                        this.menu_nav_index = None;
                                        this.update_selection_and_notify(cx, move |state| {
                                            state.select_session_from_spotlight(&sid);
                                        });
                                    },
                                )),
                            );
                        }
                        menu = menu.child(menu_divider(p));
                    }

                    if can_create_sub {
                        let row_ix = thread_row_idx;
                        thread_row_idx = thread_row_idx.saturating_add(1);
                        menu = menu.child(
                            crate::ui_kit::with_menu_focus_highlight(
                                menu_item_row(
                                    "composer-thread-new-sub",
                                    Some(IconName::GitBranchPlus),
                                    "Create new sub-session",
                                    false,
                                    false,
                                    false,
                                    p,
                                ),
                                thread_hi == Some(row_ix),
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    this.composer_thread_menu_open = false;
                                    this.menu_nav_index = None;
                                    this.handle_begin_sub_session_draft(
                                        sub_target_sid.clone(),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        );
                    }

                    if is_child {
                        let row_ix = thread_row_idx;
                        menu = menu.child(
                            crate::ui_kit::with_menu_focus_highlight(
                                menu_item_row(
                                    "composer-thread-detach",
                                    Some(IconName::Link),
                                    "Detach from parent",
                                    false,
                                    false,
                                    false,
                                    p,
                                ),
                                thread_hi == Some(row_ix),
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    this.composer_thread_menu_open = false;
                                    this.menu_nav_index = None;
                                    this.mutate_session_parent(
                                        detach_sid.clone(),
                                        None,
                                        false,
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        );
                    } else if can_attach {
                        let row_ix = thread_row_idx;
                        menu = menu.child(
                            crate::ui_kit::with_menu_focus_highlight(
                                menu_item_row(
                                    "composer-thread-attach",
                                    Some(IconName::Link),
                                    "Attach parent...",
                                    false,
                                    false,
                                    false,
                                    p,
                                ),
                                thread_hi == Some(row_ix),
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    this.composer_thread_menu_open = false;
                                    this.menu_nav_index = None;
                                    this.open_attach_parent_modal(attach_sid.clone(), window, cx);
                                },
                            )),
                        );
                    }

                    el.child(deferred(menu))
                });

            Some(
                div()
                    .w_full()
                    .max_w(px(860.0))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(project_pill)
                    .child(thread_wrap),
            )
        } else {
            None
        };

        if let Some(strip) = context_strip {
            bar = bar.child(strip);
        }

        bar = bar.child(
            div()
                .w_full()
                .max_w(px(860.0))
                .mx_auto()
                .child(composer_card),
        );

        if let Some(hint) = composer_disabled_hint(&eligibility) {
            bar = bar.child(
                div()
                    .w_full()
                    .max_w(px(860.0))
                    .mx_auto()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child(hint),
            );
        }

        bar
    }

    fn render_active_modal(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let (backdrop_id, dialog): (&'static str, Stateful<Div>) = match &self.state.active_modal {
            ActiveModal::None => return None,
            ActiveModal::Spotlight => (
                "spotlight-backdrop",
                self.render_spotlight_modal(window, cx),
            ),
            ActiveModal::LabelManager => (
                "label-manager-backdrop",
                self.render_label_manager_modal(cx),
            ),
            ActiveModal::GroupManager { project_id } => (
                "group-manager-backdrop",
                self.render_group_manager_modal(project_id, cx),
            ),
            ActiveModal::MoveProject { session_id } => (
                "move-project-backdrop",
                self.render_move_project_modal(session_id, cx),
            ),
            ActiveModal::AttachParent { session_id } => (
                "attach-parent-backdrop",
                self.render_attach_parent_modal(session_id, cx),
            ),
            ActiveModal::DeleteSessionConfirm { session_id } => (
                "delete-session-backdrop",
                self.render_delete_session_confirm_modal(session_id, cx),
            ),
            ActiveModal::WorkflowTemplateEditor { .. } => (
                "workflow-template-editor-backdrop",
                self.render_workflow_template_modal(cx),
            ),
            ActiveModal::WorkflowRunLauncher { .. } => (
                "workflow-run-launcher-backdrop",
                self.render_workflow_run_modal(cx),
            ),
            ActiveModal::WorkflowAttachEditor => (
                "workflow-attach-editor-backdrop",
                self.render_workflow_attach_modal(cx),
            ),
            ActiveModal::AutomationJobEditor => (
                "automation-job-editor-backdrop",
                self.render_automation_job_modal(cx),
            ),
            ActiveModal::AutomationDeleteConfirm => (
                "automation-delete-confirm-backdrop",
                self.render_automation_delete_confirm_modal(cx),
            ),
            ActiveModal::Settings => ("settings-backdrop", self.render_settings_modal(cx)),
            ActiveModal::ProjectManager => (
                "project-manager-backdrop",
                self.render_project_manager_modal(cx),
            ),
            ActiveModal::GitForgeAccounts => (
                "gitforge-accounts-backdrop",
                self.render_gitforge_accounts_modal(cx),
            ),
            ActiveModal::GitForgeMergeConfirm => (
                "gitforge-merge-confirm-backdrop",
                self.render_gitforge_merge_modal(cx),
            ),
            ActiveModal::GitForgeCherryPick => (
                "gitforge-cherry-pick-backdrop",
                self.render_gitforge_cherry_pick_modal(cx),
            ),
            ActiveModal::Shortcuts => ("shortcuts-backdrop", self.render_shortcuts_modal(cx)),
            ActiveModal::VoiceSettings => (
                "voice-settings-backdrop",
                self.render_voice_settings_modal(cx),
            ),
            ActiveModal::Scripts => ("scripts-backdrop", self.render_scripts_modal(cx)),
        };

        let is_spotlight = self.state.active_modal == ActiveModal::Spotlight;
        let vp = window.viewport_size();
        let mut dialog = dialog;
        if !is_spotlight {
            let max_modal_w = (f32::from(vp.width) - 40.0).max(280.0);
            let max_modal_h = (f32::from(vp.height) - 40.0).max(240.0);
            let style = dialog.style();
            style.max_size.width = Some(clamp_modal_dimension(style.max_size.width, max_modal_w));
            style.max_size.height = Some(clamp_modal_dimension(style.max_size.height, max_modal_h));
        }
        let backdrop_bg = crate::theme::modal_backdrop_color(self.state.theme.mode, p);
        let backdrop_base = if is_spotlight {
            let geom = spotlight_modal_geometry(f32::from(vp.width), f32::from(vp.height));
            div()
                .id(backdrop_id)
                .occlude()
                .absolute()
                .inset_0()
                .bg(backdrop_bg)
                .flex()
                .items_start()
                .justify_center()
                .pt(px(geom.top_offset))
                .px(px(16.0))
                .pb(px(24.0))
        } else {
            div()
                .id(backdrop_id)
                .occlude()
                .absolute()
                .inset_0()
                .bg(backdrop_bg)
                .flex()
                .items_center()
                .justify_center()
                .p(px(20.0))
        };

        Some(
            backdrop_base
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_active_modal(window, cx);
                }))
                .child(crate::motion::with_modal_enter(
                    dialog
                        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_event, _window, cx| {
                            cx.stop_propagation();
                        }),
                    ElementId::Name(format!("anim-modal-{backdrop_id}").into()),
                )),
        )
    }

    /// Independent image-lightbox overlay (backdrop + dialog), rendered above
    /// `active_modal` / inline run editors. Dismissal never touches `active_modal`.
    fn render_image_lightbox_overlay(
        &self,
        lightbox: &ImageLightboxState,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        div()
            .id("image-lightbox-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(crate::theme::modal_backdrop_color(self.state.theme.mode, p))
            .flex()
            .items_center()
            .justify_center()
            .p(px(20.0))
            .on_click(cx.listener(|this, _event, window, cx| {
                this.close_image_lightbox(window, cx);
            }))
            .child(
                self.render_image_lightbox_modal(&lightbox.path, &lightbox.name, window, cx)
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(|_event, _window, cx| {
                        cx.stop_propagation();
                    }),
            )
    }

    /// Responsive image lightbox dialog (`ObjectFit::Contain`, capped at 1100×760).
    fn render_image_lightbox_modal(
        &self,
        path: &Path,
        name: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let vp = window.viewport_size();
        let dialog_w = (f32::from(vp.width) - 64.0).clamp(360.0, 1100.0);
        let dialog_h = (f32::from(vp.height) - 64.0).clamp(280.0, 760.0);
        let path_buf = path.to_path_buf();
        let name_string = name.to_string();
        div()
            .id("image-lightbox-dialog")
            .w(px(dialog_w))
            .max_w(px(dialog_w))
            .h(px(dialog_h))
            .max_h(px(dialog_h))
            .rounded(px(12.0))
            .bg(p.bg_session_detail)
            .border_1()
            .border_color(p.border_strong)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(14.0))
                    .py(px(10.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(SharedString::from(name_string)),
                    )
                    .child(
                        div()
                            .id("image-lightbox-close-btn")
                            .flex_shrink_0()
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_strong)
                            .bg(p.bg_raised)
                            .hover(|style| style.bg(p.bg_hover))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(p.text_muted)
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.close_image_lightbox(window, cx);
                            }))
                            .child("Close"),
                    ),
            )
            .child(
                div()
                    .id("image-lightbox-image-area")
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(12.0))
                    .child(
                        img(path_buf)
                            .w_full()
                            .h_full()
                            .object_fit(ObjectFit::Contain),
                    ),
            )
    }

    fn render_spotlight_modal(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        use crate::icons::IconName;
        use crate::sidebar_view::{
            LifecycleColor, lifecycle_meta_en, project_color_name, project_icon_name,
        };

        let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let mode = self.state.theme.mode;
        let tinted = |color: Rgba, alpha: f32| Rgba { a: alpha, ..color };
        let transparent = Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let dialog_bg = ui_kit::popover_menu_bg(p);
        let strip_bg = theme::opaque_over(tinted(p.bg_raised, 0.50), dialog_bg);
        let detail_bg = theme::opaque_over(tinted(p.bg_raised, 0.32), dialog_bg);
        let focused_active_bg = theme::opaque_over(tinted(p.accent_primary, 0.20), p.bg_raised);
        let focused_active_border = tinted(p.accent_primary, 0.42);
        let hover_bg = p.menu_hover_bg;

        let vp = window.viewport_size();
        let geom = spotlight_modal_geometry(f32::from(vp.width), f32::from(vp.height));
        let is_actions_pane = self.state.spotlight.active_pane == SpotlightPaneFocus::Actions;
        let query = self.state.spotlight.query.as_str();
        let has_query = !query.trim().is_empty();

        // --- Searchbar (matches Go .spotlight-searchbar) ---
        let mut searchbar = div()
            .flex_shrink_0()
            .px(px(16.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(crate::icons::icon(IconName::Search, p.text_muted, px(18.0)).flex_shrink_0())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            if this.state.spotlight.active_pane == SpotlightPaneFocus::Actions {
                                this.state.spotlight.focus_results_pane();
                                this.sync_spotlight_input_pane_capture(cx);
                                cx.notify();
                            }
                        }),
                    )
                    .child(self.spotlight_input.clone()),
            );

        if !query.is_empty() {
            searchbar = searchbar.child(
                div()
                    .id("spotlight-clear-btn")
                    .flex_shrink_0()
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.handle_spotlight_clear_query(window, cx);
                    }))
                    .child(crate::icons::icon(IconName::X, p.text_muted, px(14.0))),
            );
        }

        searchbar = searchbar.child(
            div()
                .id("spotlight-close-btn")
                .flex_shrink_0()
                .p(px(2.0))
                .rounded(px(7.0))
                .hover(move |s| s.bg(hover_bg))
                .cursor_pointer()
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_active_modal(window, cx);
                }))
                .child(spotlight_kbd("Esc", p)),
        );

        // --- Filterbar (matches Go .spotlight-filterbar) ---
        let mut chips = div().flex().items_center().gap(px(6.0)).flex_wrap();
        for filter in SpotlightTypeFilter::ALL {
            let active = self.state.spotlight.type_filter == filter;
            let count = self.state.spotlight.type_counts.count_for(filter);
            let chip_bg = if active {
                tinted(p.accent_primary, 0.18)
            } else {
                transparent
            };
            let chip_hover_bg = if active { chip_bg } else { p.bg_hover };
            let chip_border = if active {
                tinted(p.accent_primary, 0.55)
            } else {
                p.border_hairline
            };
            let chip_ink = if active {
                p.text_primary
            } else {
                p.text_secondary
            };
            let count_ink = if active {
                p.text_secondary
            } else {
                p.text_muted
            };
            chips = chips.child(
                div()
                    .id(SharedString::from(format!(
                        "spotlight-filter-{}",
                        filter.label().to_lowercase()
                    )))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded_full()
                    .border_1()
                    .border_color(chip_border)
                    .bg(chip_bg)
                    .hover(move |s| s.bg(chip_hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(chip_ink)
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.handle_spotlight_type_filter(filter, window, cx);
                    }))
                    .child(filter.label())
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(count_ink)
                            .child(count.to_string()),
                    ),
            );
        }

        let mut filterbar = div()
            .flex_shrink_0()
            .px(px(14.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(strip_bg)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(chips),
            );

        if let Some(err) = self.state.metadata_error.as_deref() {
            filterbar = filterbar.child(
                div()
                    .w_full()
                    .text_color(p.text_primary)
                    .child(metadata_error_banner(err, p)),
            );
        }

        // --- Left Results Pane (matches Go .spotlight-results-pane) ---
        let mut results_box = div()
            .id("spotlight-results-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .min_h(px(0.0))
            .border_r_1()
            .border_color(p.border_hairline)
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.spotlight_scroll)
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(2.0));

        if self.state.spotlight.rows.is_empty() {
            let empty_title = if has_query {
                format!("No matches for \"{}\"", query.trim())
            } else {
                "No projects, groups, or sessions yet".to_string()
            };
            let empty_sub = if has_query {
                "Try another keyword or clear the active filter chip."
            } else {
                "Create a project or session to see it here."
            };
            results_box = results_box.child(
                div()
                    .w_full()
                    .py(px(36.0))
                    .px(px(20.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .child(
                        crate::icons::icon(IconName::Search, p.text_muted, px(24.0)).opacity(0.7),
                    )
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(empty_title),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.text_muted)
                            .child(empty_sub),
                    ),
            );
        } else {
            for (ix, row) in self.state.spotlight.rows.iter().enumerate() {
                match row {
                    SpotlightRow::SectionHeader(title) => {
                        results_box = results_box.child(
                            div()
                                .w_full()
                                .px(px(10.0))
                                .pt(px(if ix == 0 { 4.0 } else { 10.0 }))
                                .pb(px(4.0))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_muted)
                                .child(title.to_uppercase()),
                        );
                    }
                    SpotlightRow::Item(item) => {
                        let is_selected = self.state.spotlight.selected_row_index == Some(ix);
                        let item_to_run = item.clone();

                        let is_sub_session = match &item.kind {
                            SpotlightItemKind::Session { session_id, .. } => self
                                .state
                                .snapshot
                                .sessions
                                .iter()
                                .find(|s| s.id == *session_id)
                                .is_some_and(|s| {
                                    let pid = s.parent_session_id.trim();
                                    !pid.is_empty() && pid != s.id
                                }),
                            _ => false,
                        };

                        // Leading 18×18 glyph (matches Go renderLeadingGlyph)
                        let glyph = div()
                            .w(px(18.0))
                            .h(px(18.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(match &item.kind {
                                SpotlightItemKind::Session { status, .. } => match status {
                                    SessionStatus::WaitingPermission => {
                                        ui_kit::status_dot(p.accent_amber, px(8.0))
                                            .into_any_element()
                                    }
                                    SessionStatus::Running => {
                                        ui_kit::status_dot(p.status_positive, px(8.0))
                                            .into_any_element()
                                    }
                                    SessionStatus::Error => {
                                        ui_kit::status_dot(p.status_negative, px(8.0))
                                            .into_any_element()
                                    }
                                    SessionStatus::Idle => crate::icons::icon(
                                        if is_sub_session {
                                            IconName::GitBranch
                                        } else {
                                            IconName::MessageSquare
                                        },
                                        p.text_muted,
                                        px(15.0),
                                    )
                                    .into_any_element(),
                                },
                                SpotlightItemKind::Project { project_name, .. } => {
                                    let icon_name = project_icon_name(
                                        &self.state.project_appearance,
                                        project_name,
                                    );
                                    let color = project_color_name(
                                        &self.state.project_appearance,
                                        project_name,
                                    )
                                    .map(|c| theme::label_color_tokens(c, mode).dot)
                                    .unwrap_or(p.text_secondary);
                                    crate::icons::icon(icon_name, color, px(15.0))
                                        .into_any_element()
                                }
                                SpotlightItemKind::Group { project_name, .. } => {
                                    let color = project_color_name(
                                        &self.state.project_appearance,
                                        project_name,
                                    )
                                    .map(|c| theme::label_color_tokens(c, mode).dot)
                                    .unwrap_or(p.text_secondary);
                                    crate::icons::icon(IconName::Layers, color, px(15.0))
                                        .into_any_element()
                                }
                                SpotlightItemKind::Label { color, .. } => {
                                    let ltok = theme::label_color_tokens(color, mode);
                                    ui_kit::status_dot(ltok.dot, px(8.0)).into_any_element()
                                }
                                SpotlightItemKind::Action { action } => crate::icons::icon(
                                    spotlight_action_icon(*action),
                                    p.text_muted,
                                    px(15.0),
                                )
                                .into_any_element(),
                                SpotlightItemKind::WorkflowTemplate { .. } => {
                                    crate::icons::icon(IconName::Workflow, p.text_muted, px(15.0))
                                        .into_any_element()
                                }
                                SpotlightItemKind::WorkflowRun { status, .. } => match status {
                                    agent_desk_core::workflow::WorkflowRunStatus::Running => {
                                        ui_kit::status_dot(p.status_positive, px(8.0))
                                            .into_any_element()
                                    }
                                    agent_desk_core::workflow::WorkflowRunStatus::WaitingCheckpoint => {
                                        ui_kit::status_dot(p.accent_amber, px(8.0))
                                            .into_any_element()
                                    }
                                    agent_desk_core::workflow::WorkflowRunStatus::Failed => {
                                        ui_kit::status_dot(p.status_negative, px(8.0))
                                            .into_any_element()
                                    }
                                    _ => crate::icons::icon(
                                        IconName::Workflow,
                                        p.text_muted,
                                        px(15.0),
                                    )
                                    .into_any_element(),
                                },
                                SpotlightItemKind::AutomationJob { .. } => {
                                    crate::icons::icon(IconName::Clock, p.text_muted, px(15.0))
                                        .into_any_element()
                                }
                                SpotlightItemKind::Feature { status, .. } => match status {
                                    agent_desk_core::feature::FeatureStatus::Running
                                    | agent_desk_core::feature::FeatureStatus::Planning => {
                                        ui_kit::status_dot(p.status_positive, px(8.0))
                                            .into_any_element()
                                    }
                                    agent_desk_core::feature::FeatureStatus::WaitingConfirm
                                    | agent_desk_core::feature::FeatureStatus::Paused => {
                                        ui_kit::status_dot(p.accent_amber, px(8.0))
                                            .into_any_element()
                                    }
                                    agent_desk_core::feature::FeatureStatus::PlanFailed => {
                                        ui_kit::status_dot(p.status_negative, px(8.0))
                                            .into_any_element()
                                    }
                                    _ => crate::icons::icon(
                                        IconName::Layers,
                                        p.text_muted,
                                        px(15.0),
                                    )
                                    .into_any_element(),
                                },
                            });

                        // Inline content: title + subtle inline subtitle (matches Go .spotlight-row-content)
                        let has_subtitle = !item.subtitle.trim().is_empty();
                        let mut content = div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_baseline()
                            .gap(px(6.0))
                            .overflow_hidden()
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .when(!has_subtitle, |el| el.flex_1())
                                    .overflow_hidden()
                                    .child(render_spotlight_highlighted_title(
                                        &item.title,
                                        query,
                                        p,
                                    )),
                            );

                        if has_subtitle {
                            content = content.child(
                                div()
                                    .flex_shrink()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(p.text_muted)
                                    .child(item.subtitle.clone()),
                            );
                        }

                        // Clean minimal trailing (matches Go .spotlight-row-trailing)
                        let mut trailing = div().flex().items_center().gap(px(6.0)).flex_shrink_0();

                        if let SpotlightItemKind::Session {
                            is_pinned: true, ..
                        } = &item.kind
                        {
                            trailing = trailing.child(crate::icons::icon(
                                IconName::Pin,
                                p.accent_amber_ink,
                                px(12.0),
                            ));
                        }
                        if let SpotlightItemKind::Project { session_count, .. } = &item.kind {
                            trailing = trailing.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_muted)
                                    .child(session_count.to_string()),
                            );
                        }
                        trailing = trailing.child(
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(p.bg_raised)
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_muted)
                                .child(spotlight_kind_tag(&item.kind, is_sub_session)),
                        );

                        let (row_bg, row_border, row_hover_bg) = if is_selected && !is_actions_pane
                        {
                            (focused_active_bg, focused_active_border, focused_active_bg)
                        } else if is_selected {
                            (p.menu_active_bg, transparent, p.menu_active_bg)
                        } else {
                            (transparent, transparent, hover_bg)
                        };

                        results_box = results_box.child(
                            div()
                                .id(("spotlight-row", ix))
                                .w_full()
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(9.0))
                                .border_1()
                                .border_color(row_border)
                                .bg(row_bg)
                                .hover(move |style| style.bg(row_hover_bg))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                                    if *hovered {
                                        this.handle_spotlight_hover_row(ix, cx);
                                    }
                                }))
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    this.execute_spotlight_item(item_to_run.clone(), window, cx);
                                }))
                                .child(glyph)
                                .child(content)
                                .child(trailing),
                        );
                    }
                }
            }
        }

        // --- Right Detail Pane (matches Go SpotlightDetailPane.tsx) ---
        let mut detail_pane = div()
            .id("spotlight-detail-scroll")
            .w(px(geom.detail_width))
            .flex_shrink_0()
            .h_full()
            .min_h(px(0.0))
            .bg(detail_bg)
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.spotlight_detail_scroll)
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(12.0));

        if let Some(active_item) = self.state.active_spotlight_item().cloned() {
            let preview = build_spotlight_preview(&self.state, &active_item);
            let ctx_actions = build_spotlight_context_actions(&self.state, &active_item);

            let detail_icon_name = match &active_item.kind {
                SpotlightItemKind::Session { .. } => {
                    if preview.is_sub_session {
                        IconName::GitBranch
                    } else {
                        IconName::MessageSquare
                    }
                }
                SpotlightItemKind::Project { project_name, .. } => {
                    project_icon_name(&self.state.project_appearance, project_name)
                }
                SpotlightItemKind::Group { .. } => IconName::Layers,
                SpotlightItemKind::Label { .. } => IconName::Tag,
                SpotlightItemKind::Action { action } => spotlight_action_icon(*action),
                SpotlightItemKind::WorkflowTemplate { .. }
                | SpotlightItemKind::WorkflowRun { .. } => IconName::Workflow,
                SpotlightItemKind::AutomationJob { .. } => IconName::Clock,
                SpotlightItemKind::Feature { .. } => IconName::Layers,
            };

            let (icon_box_bg, icon_tint) = if let SpotlightItemKind::Label { color, .. } =
                &active_item.kind
            {
                let ltok = theme::label_color_tokens(color, mode);
                (ltok.bg, ltok.ink)
            } else if let Some(proj_name) = preview.project_name_for_color.as_deref()
                && let Some(cname) = project_color_name(&self.state.project_appearance, proj_name)
            {
                let ltok = theme::label_color_tokens(cname, mode);
                (ltok.bg, ltok.ink)
            } else {
                (p.bg_raised, p.text_secondary)
            };

            let title_row = div()
                .flex()
                .items_start()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded(px(8.0))
                        .bg(icon_box_bg)
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(crate::icons::icon(detail_icon_name, icon_tint, px(15.0))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child(preview.title.clone()),
                        )
                        .when(!preview.subtitle.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(p.text_muted)
                                    .child(preview.subtitle.clone()),
                            )
                        }),
                );

            let mut stats_row = div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(12.0))
                .text_color(p.text_secondary);
            if let Some(dot) = preview.status_dot {
                let dot_color = match dot {
                    SpotlightStatusDot::Warn => p.accent_amber,
                    SpotlightStatusDot::Run => p.status_positive,
                    SpotlightStatusDot::Error => p.status_negative,
                    SpotlightStatusDot::Idle => p.text_muted,
                };
                stats_row = stats_row.child(ui_kit::status_dot(dot_color, px(7.0)));
            }
            stats_row = stats_row.child(preview.stats_text.clone());

            let has_badges = preview.lifecycle_state.is_some()
                || !preview.badges.is_empty()
                || !preview.label_ids.is_empty();
            let mut badges_row = div().flex().flex_wrap().gap(px(5.0));

            if let Some(lc_state) = preview.lifecycle_state {
                let meta = lifecycle_meta_en(lc_state);
                let lc_ink = match meta.color_key {
                    LifecycleColor::Active => p.text_secondary,
                    LifecycleColor::OnHold => p.accent_amber_ink,
                    LifecycleColor::Complete => p.status_positive_ink,
                    LifecycleColor::Dropped => p.status_negative_ink,
                };
                badges_row = badges_row.child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded_full()
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(lc_ink)
                        .child(crate::icons::icon(meta.icon, lc_ink, px(11.0)))
                        .child(meta.label),
                );
            }

            for badge in &preview.badges {
                let (b_bg, b_border, b_ink) = match badge.tone {
                    SpotlightBadgeTone::Default => {
                        (p.bg_raised, p.border_hairline, p.text_secondary)
                    }
                    SpotlightBadgeTone::Accent => {
                        (p.bg_raised, tinted(p.accent_primary, 0.42), p.text_primary)
                    }
                    SpotlightBadgeTone::Positive => (
                        p.status_positive_surface,
                        p.status_positive_border,
                        p.status_positive_ink,
                    ),
                    SpotlightBadgeTone::Warn => (
                        p.accent_amber_surface,
                        p.accent_amber_border,
                        p.accent_amber_ink,
                    ),
                };
                badges_row = badges_row.child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded_full()
                        .border_1()
                        .border_color(b_border)
                        .bg(b_bg)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(b_ink)
                        .child(badge.label.clone()),
                );
            }

            let mut seen_lbls = HashSet::new();
            for lid in preview
                .label_ids
                .iter()
                .filter(|id| seen_lbls.insert(id.as_str()))
            {
                if let Some(lbl) = self.labels_by_id.get(lid.as_str()) {
                    let ltok = theme::label_color_tokens(&lbl.color, mode);
                    badges_row = badges_row.child(
                        div()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded_full()
                            .border_1()
                            .border_color(ltok.border)
                            .bg(ltok.bg)
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ltok.ink)
                            .child(ui_kit::status_dot(ltok.dot, px(6.0)))
                            .child(lbl.name.clone()),
                    );
                }
            }

            let mut preview_header = div()
                .flex_shrink_0()
                .pb(px(10.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(title_row)
                .child(stats_row);

            if has_badges {
                preview_header = preview_header.child(badges_row);
            }

            if let Some(summary) = preview.summary_text {
                preview_header = preview_header.child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(17.5))
                        .text_color(p.text_secondary)
                        .child(truncate_chars(&summary, 140)),
                );
            }

            // Actions list (matches Go .spotlight-actions-list)
            let mut actions_box = div().flex_shrink_0().flex().flex_col().gap(px(3.0)).child(
                div()
                    .px(px(6.0))
                    .pb(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child("ACTIONS"),
            );

            for (act_ix, act) in ctx_actions.into_iter().enumerate() {
                let is_act_active = is_actions_pane
                    && !act.disabled
                    && self.state.spotlight.selected_action_index == act_ix;
                let (act_bg, act_border, act_hover_bg) = if act.disabled {
                    (transparent, transparent, transparent)
                } else if act.is_danger {
                    if is_act_active {
                        (
                            p.status_negative_surface,
                            p.status_negative_border,
                            p.status_negative_surface,
                        )
                    } else {
                        (transparent, transparent, p.status_negative_surface)
                    }
                } else if is_act_active {
                    (focused_active_bg, focused_active_border, focused_active_bg)
                } else {
                    (transparent, transparent, hover_bg)
                };

                let act_color = if act.disabled {
                    p.text_muted
                } else if act.is_danger {
                    p.status_negative_ink
                } else {
                    p.text_primary
                };

                let act_icon_color = if act.disabled {
                    p.text_muted
                } else if act.is_danger {
                    p.status_negative_ink
                } else {
                    p.text_secondary
                };

                let item_for_act = active_item.clone();
                let act_id = act.id;
                let act_icon = spotlight_context_action_icon(act.id);

                let main_part = div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(crate::icons::icon(act_icon, act_icon_color, px(14.0)).flex_shrink_0())
                    .child(div().min_w(px(0.0)).truncate().child(act.label));

                let mut trailing_part = div().flex().items_center().gap(px(6.0)).flex_shrink_0();

                if act.disabled {
                    trailing_part = trailing_part.child(crate::icons::icon(
                        IconName::Lock,
                        p.text_muted,
                        px(12.0),
                    ));
                }
                if let Some(badge) = act.badge {
                    trailing_part = trailing_part.child(
                        div()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded_full()
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .text_size(px(10.5))
                            .text_color(p.text_secondary)
                            .child(badge),
                    );
                }
                if let Some(hint) = act.shortcut_hint {
                    trailing_part = trailing_part.child(spotlight_kbd(hint, p));
                }

                let mut row = div()
                    .id(("spotlight-action-row", act_ix))
                    .w_full()
                    .px(px(9.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(act_border)
                    .bg(act_bg)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(act_color)
                    .child(main_part)
                    .child(trailing_part);

                if act.disabled {
                    row = row.opacity(0.5);
                } else {
                    row = row
                        .hover(move |s| s.bg(act_hover_bg))
                        .cursor_pointer()
                        .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                            if *hovered {
                                this.handle_spotlight_hover_action(act_ix, cx);
                            }
                        }))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.execute_spotlight_context_action(
                                item_for_act.clone(),
                                act_id,
                                window,
                                cx,
                            );
                        }));
                }
                actions_box = actions_box.child(row);
            }

            detail_pane = detail_pane.child(preview_header).child(actions_box);
        } else {
            detail_pane = detail_pane.child(
                div()
                    .flex_1()
                    .py(px(36.0))
                    .px(px(20.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("Select a project, group, or session to view actions."),
            );
        }

        // --- Body (2 columns, matches Go 1.15fr / 0.85fr) ---
        let body = div()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_hidden()
            .flex()
            .flex_row()
            .child(results_box)
            .child(detail_pane);

        // --- Footer (matches Go .spotlight-footer with <kbd> chips) ---
        let hint_pair = |key: &'static str, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(spotlight_kbd(key, p))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(p.text_muted)
                        .child(label),
                )
        };
        let footer = div()
            .flex_shrink_0()
            .px(px(14.0))
            .py(px(8.0))
            .border_t_1()
            .border_color(p.border_hairline)
            .rounded_b(px(15.0))
            .bg(strip_bg)
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(hint_pair("↑↓", "Navigate"))
            .child(hint_pair("↵", if is_actions_pane { "Run" } else { "Open" }))
            .child(hint_pair("Tab", "Actions"))
            .child(hint_pair(
                "Esc",
                if is_actions_pane { "Back" } else { "Close" },
            ));

        div()
            .id("spotlight-modal")
            .w(px(geom.width))
            .max_w_full()
            .h(px(geom.max_height))
            .max_h(px(geom.max_height))
            .rounded(px(16.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(dialog_bg)
            .shadow(vec![
                BoxShadow {
                    color: rgba(0x0000006b).into(),
                    offset: point(px(0.0), px(24.0)),
                    blur_radius: px(64.0),
                    spread_radius: px(0.0),
                },
                BoxShadow {
                    color: rgba(0x00000038).into(),
                    offset: point(px(0.0), px(4.0)),
                    blur_radius: px(16.0),
                    spread_radius: px(0.0),
                },
            ])
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(searchbar)
            .child(filterbar)
            .child(body)
            .child(footer)
    }

    fn render_label_manager_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let is_editing = self.state.label_form.editing_label_id.is_some();
        let submitting = self.state.label_form.submitting || self.state.metadata_pending;
        let selected_color = self.state.label_form.color.as_deref();
        let usage_counts = label_usage_counts(&self.state);

        let header = div()
            .px(px(14.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child("Quản lý nhãn"),
            )
            .child(
                div()
                    .id("label-manager-close-btn")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_muted)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_active_modal(window, cx);
                    }))
                    .child("✕"),
            );

        let mut submit_btn = div()
            .id("label-form-submit-btn")
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD);
        if submitting {
            submit_btn = submit_btn
                .bg(p.bg_hover)
                .text_color(p.text_muted)
                .child("Đang lưu...");
        } else {
            submit_btn = submit_btn
                .bg(p.btn_primary_bg)
                .hover(|style| style.bg(p.btn_primary_hover))
                .cursor_pointer()
                .text_color(p.btn_primary_ink)
                .on_click(cx.listener(|this, _event, window, cx| {
                    let name = this.label_name_input.read(cx).content().to_string();
                    this.submit_label_form(name, window, cx);
                }))
                .child(if is_editing { "Lưu" } else { "Tạo nhãn" });
        }

        let mut input_row = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(self.label_name_input.clone()),
            )
            .child(submit_btn);

        if is_editing {
            input_row = input_row.child(
                div()
                    .id("label-form-cancel-edit-btn")
                    .flex_shrink_0()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(p.bg_hover)
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.cancel_label_edit(window, cx);
                    }))
                    .child("Hủy"),
            );
        }

        let mut color_row = div().flex().items_center().flex_wrap().gap(px(8.0));
        if !is_editing {
            let auto_selected = selected_color.is_none();
            color_row = color_row.child(
                div()
                    .id("label-color-auto")
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(if auto_selected {
                        p.focus_ring
                    } else {
                        p.border_strong
                    })
                    .bg(if auto_selected {
                        crate::theme::status_tint_for_hex(0x2563eb, 0.200, p)
                    } else {
                        p.bg_raised
                    })
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(if auto_selected {
                        crate::theme::status_ink_for_hex(0xbfdbfe, p)
                    } else {
                        p.text_muted
                    })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.label_form.color = None;
                        cx.notify();
                    }))
                    .child("Màu tự động"),
            );
        }

        for (idx, color_name) in VALID_LABEL_COLORS.iter().enumerate() {
            let color_rgb = label_color_rgb(color_name);
            let is_picked = selected_color.is_some_and(|c| c.eq_ignore_ascii_case(color_name));
            let next_color = (*color_name).to_string();
            color_row = color_row.child(
                div()
                    .id(("label-color-swatch", idx))
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_full()
                    .border_2()
                    .border_color(if is_picked {
                        gpui::Rgba {
                            a: 0.42,
                            ..crate::theme::status_ink_for_hex(0xffffff, p)
                        }
                    } else {
                        p.border_hairline
                    })
                    .bg(rgb(color_rgb))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.btn_primary_ink)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.label_form.color = Some(next_color.clone());
                        cx.notify();
                    }))
                    .when(is_picked, |el| el.child("✓")),
            );
        }

        let mut form_box = div()
            .p(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child(if is_editing {
                        "Chỉnh sửa nhãn"
                    } else {
                        "Tạo nhãn mới"
                    }),
            )
            .child(input_row)
            .child(color_row);

        if let Some(err) = self.state.metadata_error.as_deref() {
            form_box = form_box.child(metadata_error_banner(err, p));
        }

        let mut list_box = div()
            .w_full()
            .min_w_0()
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(6.0));

        if self.state.snapshot.labels.is_empty() {
            list_box = list_box.child(empty_state_card("Chưa có nhãn nào."));
        } else {
            for (idx, label) in self.state.snapshot.labels.iter().enumerate() {
                let count = usage_counts.get(&label.id).copied().unwrap_or(0);
                let dot_color = label_color_rgb(&label.color);
                let pending_delete = self.state.label_form.pending_delete_label_id.as_deref()
                    == Some(label.id.as_str());
                let is_being_edited =
                    self.state.label_form.editing_label_id.as_deref() == Some(label.id.as_str());

                let mut actions = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
                if pending_delete {
                    let del_id = label.id.clone();
                    actions = actions
                        .child(
                            div()
                                .id(("label-delete-confirm", idx))
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .bg(p.status_negative)
                                .hover(|style| style.bg(p.status_negative))
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.btn_primary_ink)
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    this.confirm_delete_label(del_id.clone(), window, cx);
                                }))
                                .child("Xác nhận xóa"),
                        )
                        .child(
                            div()
                                .id(("label-delete-cancel", idx))
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .bg(p.bg_hover)
                                .hover(|style| style.bg(p.bg_hover))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.state.label_form.cancel_delete();
                                    cx.notify();
                                }))
                                .child("Hủy"),
                        );
                } else {
                    let edit_label = label.clone();
                    let req_del_id = label.id.clone();
                    actions = actions
                        .child(
                            div()
                                .id(("label-edit-btn", idx))
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .bg(p.bg_hover)
                                .hover(|style| style.bg(p.bg_hover))
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    this.start_edit_label(edit_label.clone(), window, cx);
                                }))
                                .child("Sửa"),
                        )
                        .child(
                            div()
                                .id(("label-delete-btn", idx))
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .bg(p.status_negative_surface)
                                .hover(|style| style.bg(p.status_negative_surface))
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.state.label_form.request_delete(req_del_id.clone());
                                    cx.notify();
                                }))
                                .child("Xóa"),
                        );
                }

                list_box = list_box.child(
                    div()
                        .id(("label-manager-row", idx))
                        .w_full()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(if is_being_edited {
                            p.focus_ring
                        } else {
                            p.border_hairline
                        })
                        .bg(p.bg_raised)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .flex_1()
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .w(px(10.0))
                                        .h(px(10.0))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(rgb(dot_color)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .child(label.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(px(999.0))
                                        .bg(p.bg_hover)
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(format!("{count} phiên")),
                                ),
                        )
                        .child(actions),
                );
            }
        }

        div()
            .id("label-manager-modal")
            .w(px(520.0))
            .max_w_full()
            .max_h(px(600.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(form_box)
            .child(
                div()
                    .id("label-manager-scroll")
                    .flex_1()
                    .min_h(px(120.0))
                    .max_h(px(340.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&self.label_manager_scroll)
                    .child(list_box),
            )
    }

    fn render_group_manager_modal(
        &self,
        project_id: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let project = self
            .state
            .snapshot
            .projects
            .iter()
            .find(|proj| proj.id == project_id);
        let project_name = project
            .map(|p| p.name.clone())
            .unwrap_or_else(|| project_id.to_string());
        let is_editing = self.state.group_form.editing_group_id.is_some();
        let submitting = self.state.metadata_pending;
        let usage_counts = group_usage_counts(&self.state);

        let mut project_groups: Vec<&SessionGroup> = self
            .state
            .snapshot
            .groups
            .iter()
            .filter(|grp| grp.project_id == project_id)
            .collect();
        project_groups.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });

        let project_roots: Vec<&Session> = match project {
            Some(proj) => self
                .state
                .snapshot
                .sessions
                .iter()
                .filter(|sess| {
                    sess.parent_session_id.trim().is_empty()
                        && session_belongs_to_project(sess, proj)
                })
                .collect(),
            None => Vec::new(),
        };

        let header = div()
            .px(px(14.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(format!("Quản lý nhóm · {project_name}")),
            )
            .child(
                div()
                    .id("group-manager-close-btn")
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_muted)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_active_modal(window, cx);
                    }))
                    .child("✕"),
            );

        let mut submit_btn = div()
            .id("group-form-submit-btn")
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD);
        if submitting {
            submit_btn = submit_btn
                .bg(p.bg_hover)
                .text_color(p.text_muted)
                .child("Đang lưu...");
        } else {
            submit_btn = submit_btn
                .bg(p.btn_primary_bg)
                .hover(|style| style.bg(p.btn_primary_hover))
                .cursor_pointer()
                .text_color(p.btn_primary_ink)
                .on_click(cx.listener(|this, _event, window, cx| {
                    let name = this.group_name_input.read(cx).content().to_string();
                    this.submit_group_form(name, window, cx);
                }))
                .child(if is_editing { "Lưu" } else { "Tạo nhóm" });
        }

        let mut input_row = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(self.group_name_input.clone()),
            )
            .child(submit_btn);

        if is_editing {
            let mut cancel_btn = div()
                .id("group-form-cancel-edit-btn")
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(p.bg_hover)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if submitting {
                    p.text_muted
                } else {
                    p.text_secondary
                });
            if !submitting {
                cancel_btn = cancel_btn
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.cancel_group_edit(window, cx);
                    }));
            }
            input_row = input_row.child(cancel_btn.child("Hủy"));
        }

        let mut members_box = div()
            .id("group-members-scroll")
            .w_full()
            .max_h(px(136.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.group_members_scroll)
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(4.0));

        if project_roots.is_empty() {
            members_box = members_box.child(
                div()
                    .px(px(6.0))
                    .py(px(4.0))
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Chưa có phiên gốc nào trong dự án."),
            );
        } else {
            let editing_gid = self.state.group_form.editing_group_id.as_deref();
            for (idx, sess) in project_roots.into_iter().enumerate() {
                let checked = self.state.group_form.member_session_ids.contains(&sess.id);
                let sess_title = if sess.title.trim().is_empty() {
                    sess.id.clone()
                } else {
                    sess.title.clone()
                };
                let other_group_name = (!sess.group_id.trim().is_empty()
                    && Some(sess.group_id.trim()) != editing_gid)
                    .then(|| {
                        self.groups_by_id
                            .get(sess.group_id.trim())
                            .map(|g| g.name.clone())
                    })
                    .flatten();
                let toggle_sid = sess.id.clone();

                let mut row = div()
                    .id(("group-member-opt", idx))
                    .w_full()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if checked {
                        crate::theme::status_tint_for_hex(0x06b6d4, 0.439, p)
                    } else {
                        p.border_hairline
                    })
                    .bg(if checked {
                        crate::theme::status_tint_for_hex(0x06b6d4, 0.110, p)
                    } else {
                        p.bg_raised
                    })
                    .when(submitting, |el| el.opacity(0.6))
                    .when(!submitting, |el| {
                        el.hover(move |style| {
                            style.bg(if checked {
                                crate::theme::status_tint_for_hex(0x06b6d4, 0.169, p)
                            } else {
                                p.bg_hover
                            })
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                if this.state.metadata_pending {
                                    return;
                                }
                                this.state.group_form.toggle_member(&toggle_sid);
                                cx.notify();
                            },
                        ))
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if checked {
                                        crate::theme::status_ink_for_hex(0x67e8f9, p)
                                    } else {
                                        p.text_muted
                                    })
                                    .child(if checked { "[✓]" } else { "[ ]" }),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .child(sess_title),
                            ),
                    );
                if let Some(other_name) = other_group_name {
                    row = row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(p.bg_hover)
                            .text_size(px(10.0))
                            .text_color(p.text_muted)
                            .child(format!("Nhóm: {}", truncate_chars(&other_name, 14))),
                    );
                }
                members_box = members_box.child(row);
            }
        }

        let mut form_box = div()
            .p(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child(if is_editing {
                        "Chỉnh sửa nhóm"
                    } else {
                        "Tạo nhóm mới"
                    }),
            )
            .child(input_row)
            .child(div().text_xs().text_color(p.text_muted).child(format!(
                "Thành viên nhóm ({} phiên gốc được chọn):",
                self.state.group_form.member_session_ids.len()
            )))
            .child(members_box);

        if let Some(err) = self.state.metadata_error.as_deref() {
            form_box = form_box.child(metadata_error_banner(err, p));
        }

        let mut list_box = div()
            .w_full()
            .min_w_0()
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(6.0));

        if project_groups.is_empty() {
            list_box = list_box.child(empty_state_card("Dự án này chưa có nhóm nào."));
        } else {
            for (idx, grp) in project_groups.into_iter().enumerate() {
                let count = usage_counts.get(&grp.id).copied().unwrap_or(0);
                let pending_delete = self.state.group_form.pending_delete_group_id.as_deref()
                    == Some(grp.id.as_str());
                let is_being_edited =
                    self.state.group_form.editing_group_id.as_deref() == Some(grp.id.as_str());

                let mut actions = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
                if pending_delete {
                    let del_id = grp.id.clone();
                    let mut confirm_btn = div()
                        .id(("group-delete-confirm", idx))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD);
                    if submitting {
                        confirm_btn = confirm_btn.bg(p.bg_hover).text_color(p.text_muted);
                    } else {
                        confirm_btn = confirm_btn
                            .bg(p.status_negative)
                            .hover(|style| style.bg(p.status_negative))
                            .cursor_pointer()
                            .text_color(p.btn_primary_ink)
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.confirm_delete_group(del_id.clone(), window, cx);
                            }));
                    }

                    let mut cancel_btn = div()
                        .id(("group-delete-cancel", idx))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(p.bg_hover)
                        .text_xs()
                        .text_color(if submitting {
                            p.text_muted
                        } else {
                            p.text_secondary
                        });
                    if !submitting {
                        cancel_btn = cancel_btn
                            .hover(|style| style.bg(p.bg_hover))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                if this.state.metadata_pending {
                                    return;
                                }
                                this.state.group_form.cancel_delete();
                                cx.notify();
                            }));
                    }

                    actions = actions
                        .child(confirm_btn.child("Xác nhận xóa"))
                        .child(cancel_btn.child("Hủy"));
                } else {
                    let edit_group = grp.clone();
                    let req_del_id = grp.id.clone();
                    let mut edit_btn = div()
                        .id(("group-edit-btn", idx))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(p.bg_hover)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if submitting {
                            p.text_muted
                        } else {
                            p.text_secondary
                        });
                    if !submitting {
                        edit_btn = edit_btn
                            .hover(|style| style.bg(p.bg_hover))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.start_edit_group(edit_group.clone(), window, cx);
                            }));
                    }

                    let mut delete_btn = div()
                        .id(("group-delete-btn", idx))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM);
                    if submitting {
                        delete_btn = delete_btn.bg(p.bg_hover).text_color(p.text_muted);
                    } else {
                        delete_btn = delete_btn
                            .bg(p.status_negative_surface)
                            .hover(|style| style.bg(p.status_negative_surface))
                            .cursor_pointer()
                            .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                if this.state.metadata_pending {
                                    return;
                                }
                                this.state.group_form.request_delete(req_del_id.clone());
                                cx.notify();
                            }));
                    }

                    actions = actions
                        .child(edit_btn.child("Sửa"))
                        .child(delete_btn.child("Xóa"));
                }

                list_box = list_box.child(
                    div()
                        .id(("group-manager-row", idx))
                        .w_full()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(if is_being_edited {
                            gpui::Rgba {
                                a: 0.42,
                                ..p.diff_renamed_ink
                            }
                        } else {
                            p.border_hairline
                        })
                        .bg(p.bg_raised)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .flex_1()
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .w(px(9.0))
                                        .h(px(9.0))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(p.diff_renamed_ink),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .child(grp.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(px(999.0))
                                        .bg(p.bg_hover)
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(format!("{count} phiên")),
                                ),
                        )
                        .child(actions),
                );
            }
        }

        div()
            .id("group-manager-modal")
            .w(px(560.0))
            .max_w_full()
            .max_h(px(640.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(form_box)
            .child(
                div()
                    .id("group-manager-scroll")
                    .flex_1()
                    .min_h(px(100.0))
                    .max_h(px(240.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&self.group_manager_scroll)
                    .child(list_box),
            )
    }

    fn render_attach_parent_modal(
        &self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let session = self
            .state
            .snapshot
            .sessions
            .iter()
            .chain(self.state.synthetic_sessions.values())
            .find(|sess| sess.id == session_id);
        let session_title = session
            .map(|s| {
                if s.title.trim().is_empty() {
                    s.id.clone()
                } else {
                    s.title.clone()
                }
            })
            .unwrap_or_else(|| session_id.to_string());
        let has_children = !self.state.child_sessions_of(session_id).is_empty();
        let candidates = self.state.valid_parent_candidates_for(session_id);

        let header = div()
            .px(px(14.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Gắn làm phiên con của"),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(session_title),
                    ),
            )
            .child(
                div()
                    .id("attach-parent-close-btn")
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_muted)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_active_modal(window, cx);
                    }))
                    .child("✕"),
            );

        let mut modal = div()
            .id("attach-parent-modal")
            .w(px(500.0))
            .max_w_full()
            .max_h(px(560.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header);

        if has_children {
            modal = modal.child(
                div()
                    .mx(px(12.0))
                    .mt(px(10.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                    .child("Phiên này đang có phiên con nên không thể gắn làm phiên con (chỉ hỗ trợ tối đa 1 cấp)."),
            );
        }

        if let Some(err) = self.state.metadata_error.as_deref() {
            modal = modal.child(metadata_error_banner(err, p).mx(px(12.0)).mt(px(10.0)));
        }

        let mut list_box = div()
            .w_full()
            .min_w_0()
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(6.0));

        if candidates.is_empty() {
            if !has_children {
                list_box = list_box.child(empty_state_card(
                    "Không có phiên gốc hợp lệ nào để làm phiên cha.",
                ));
            }
        } else {
            for (idx, candidate) in candidates.into_iter().enumerate() {
                let candidate_title = if candidate.title.trim().is_empty() {
                    candidate.id.clone()
                } else {
                    candidate.title.clone()
                };
                let subtitle = if candidate.project_name.trim().is_empty() {
                    candidate.agent_type.display_name().to_string()
                } else {
                    format!(
                        "{} · {}",
                        candidate.project_name.trim(),
                        candidate.agent_type.display_name()
                    )
                };
                let group_pill = (!candidate.group_id.trim().is_empty())
                    .then(|| self.groups_by_id.get(candidate.group_id.trim()))
                    .flatten();
                let disabled = self.state.metadata_pending;

                let mut row = div()
                    .id(("attach-parent-candidate", idx))
                    .w_full()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(if disabled { p.bg_card } else { p.bg_raised })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if disabled {
                                        p.text_muted
                                    } else {
                                        p.text_primary
                                    })
                                    .child(candidate_title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(subtitle),
                            ),
                    );

                if let Some(grp) = group_pill {
                    row = row.child(render_group_pill(&grp.name, p));
                }

                if !disabled {
                    let target_cid = session_id.to_string();
                    let target_pid = candidate.id.clone();
                    row = crate::ui_kit::with_menu_focus_highlight(
                        row,
                        self.modal_nav_index == Some(idx),
                        p,
                    )
                    .cursor_pointer()
                    .hover(|style| style.bg(p.bg_hover))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.modal_nav_index = None;
                        this.mutate_session_parent(
                            target_cid.clone(),
                            Some(target_pid.clone()),
                            true,
                            window,
                            cx,
                        );
                    }));
                }

                list_box = list_box.child(row);
            }
        }

        modal.child(
            div()
                .id("attach-parent-scroll")
                .flex_1()
                .min_h(px(120.0))
                .max_h(px(380.0))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .track_scroll(&self.attach_parent_scroll)
                .child(list_box),
        )
    }

    fn render_move_project_modal(&self, session_id: &str, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let session = self
            .state
            .snapshot
            .sessions
            .iter()
            .chain(self.state.synthetic_sessions.values())
            .find(|sess| sess.id == session_id);
        let session_title = session
            .map(|s| {
                if s.title.trim().is_empty() {
                    s.id.clone()
                } else {
                    s.title.clone()
                }
            })
            .unwrap_or_else(|| session_id.to_string());
        let current_ws_norm = session
            .map(|s| normalize_project_path_for_compare(&s.workspace_path))
            .unwrap_or_default();
        let current_proj_key = session
            .map(|s| normalize_project_key(&s.project_name))
            .unwrap_or_default();

        let in_workflow = self.state.has_active_workflow_for_session(session_id);
        let is_active = is_session_active_for_metadata(&self.state, session_id);
        let has_queue = session_has_queued_prompts(&self.state, session_id);
        let blocked_reason = if in_workflow {
            Some(
                "Phiên đang gắn với workflow chưa kết thúc — hãy hoàn tất hoặc hủy workflow trước.",
            )
        } else if is_active {
            Some("Không thể đổi dự án khi phiên đang chạy hoặc chờ duyệt.")
        } else if has_queue {
            Some("Không thể đổi dự án khi phiên vẫn còn tin nhắn trong hàng chờ.")
        } else {
            None
        };

        let header = div()
            .px(px(14.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Đổi dự án cho phiên"),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(session_title),
                    ),
            )
            .child(
                div()
                    .id("move-project-close-btn")
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_muted)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_active_modal(window, cx);
                    }))
                    .child("✕"),
            );

        let mut modal = div()
            .id("move-project-modal")
            .w(px(480.0))
            .max_w_full()
            .max_h(px(540.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header);

        if let Some(reason) = blocked_reason {
            modal = modal.child(
                div()
                    .mx(px(12.0))
                    .mt(px(10.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                    .child(reason),
            );
        }
        if let Some(err) = self.state.metadata_error.as_deref() {
            modal = modal.child(metadata_error_banner(err, p).mx(px(12.0)).mt(px(10.0)));
        }

        let mut list_box = div()
            .w_full()
            .min_w_0()
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(6.0));

        if self.state.snapshot.projects.is_empty() {
            list_box = list_box.child(empty_state_card("Không có dự án nào khả dụng."));
        } else {
            for (idx, proj) in self.state.snapshot.projects.iter().enumerate() {
                let proj_ws_norm = normalize_project_path_for_compare(&proj.path);
                let is_current = (!current_ws_norm.is_empty() && proj_ws_norm == current_ws_norm)
                    || (current_ws_norm.is_empty()
                        && !current_proj_key.is_empty()
                        && normalize_project_key(&proj.name) == current_proj_key);
                let dir_exists =
                    !proj.path.trim().is_empty() && Path::new(proj.path.trim()).is_dir();
                let disabled = is_current
                    || blocked_reason.is_some()
                    || self.state.metadata_pending
                    || !dir_exists;

                let mut row = div()
                    .id(("move-project-row", idx))
                    .w_full()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(if is_current {
                        p.focus_ring
                    } else {
                        p.border_hairline
                    })
                    .bg(if disabled { p.bg_card } else { p.bg_raised })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if disabled {
                                        p.text_muted
                                    } else {
                                        p.text_primary
                                    })
                                    .child(proj.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(proj.path.clone()),
                            ),
                    );

                if is_current {
                    row = row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .bg(crate::theme::status_tint_for_hex(0x2563eb, 0.149, p))
                            .text_xs()
                            .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                            .child("Hiện tại"),
                    );
                } else if !dir_exists {
                    row = row.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(crate::theme::status_ink_for_hex(0xf87171, p))
                            .child("Thiếu thư mục"),
                    );
                }

                if !disabled {
                    let target_sid = session_id.to_string();
                    let target_pid = proj.id.clone();
                    let target_ws = proj.path.clone();
                    row = crate::ui_kit::with_menu_focus_highlight(
                        row,
                        self.modal_nav_index == Some(idx),
                        p,
                    )
                    .cursor_pointer()
                    .hover(|style| style.bg(p.bg_hover))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.modal_nav_index = None;
                        this.confirm_move_project(
                            target_sid.clone(),
                            target_pid.clone(),
                            target_ws.clone(),
                            window,
                            cx,
                        );
                    }));
                }

                list_box = list_box.child(row);
            }
        }

        modal.child(
            div()
                .id("move-project-scroll")
                .flex_1()
                .min_h(px(120.0))
                .max_h(px(360.0))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .track_scroll(&self.move_project_scroll)
                .child(list_box),
        )
    }

    fn render_delete_session_confirm_modal(
        &self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let session = self
            .state
            .snapshot
            .sessions
            .iter()
            .chain(self.state.synthetic_sessions.values())
            .find(|sess| sess.id == session_id);
        let session_title = session
            .map(|s| {
                if s.title.trim().is_empty() {
                    s.id.clone()
                } else {
                    s.title.clone()
                }
            })
            .unwrap_or_else(|| session_id.to_string());
        let in_workflow = self.state.has_active_workflow_for_session(session_id);
        let is_active = is_session_active_for_metadata(&self.state, session_id);
        let confirm_disabled = is_active || self.state.metadata_pending;

        let header = div()
            .px(px(14.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child("Xác nhận xóa phiên"),
            )
            .child(
                div()
                    .id("delete-session-close-btn")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_muted)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_active_modal(window, cx);
                    }))
                    .child("✕"),
            );

        let child_count = self.state.child_sessions_of(session_id).len();
        let mut body = div()
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .child(format!("Ẩn phiên \"{session_title}\"?")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(
                        "Phiên sẽ bị ẩn khỏi Agent Desk (Desktop & Mobile). Dữ liệu gốc của Antigravity và tệp trong thư mục dự án trên đĩa vẫn được giữ nguyên.",
                    ),
            );

        if child_count > 0 {
            body = body.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0x06b6d4, 0.267, p))
                    .bg(crate::theme::status_tint_for_hex(0x06b6d4, 0.078, p))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xa5f3fc, p))
                    .child(format!(
                        "Phiên này đang có {child_count} phiên con — khi ẩn, các phiên con sẽ được tách thành phiên độc lập."
                    )),
            );
        }

        if is_active {
            body = body.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                    .child(if in_workflow {
                        "Phiên đang gắn với workflow chưa kết thúc — hãy hoàn tất hoặc hủy workflow trước khi xóa."
                    } else {
                        "Phiên đang chạy hoặc chờ duyệt — hãy dừng phiên trước khi xóa."
                    }),
            );
        }

        if let Some(err) = self.state.metadata_error.as_deref() {
            body = body.child(metadata_error_banner(err, p));
        }

        let mut confirm_btn = div()
            .id("delete-session-confirm-btn")
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD);
        if confirm_disabled {
            confirm_btn = confirm_btn.bg(p.bg_hover).text_color(p.text_muted).child(
                if self.state.metadata_pending {
                    "Đang xóa..."
                } else {
                    "Xóa phiên"
                },
            );
        } else {
            let sid = session_id.to_string();
            confirm_btn = confirm_btn
                .bg(p.status_negative)
                .hover(|style| style.bg(p.status_negative))
                .cursor_pointer()
                .text_color(p.btn_primary_ink)
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.confirm_delete_session(sid.clone(), window, cx);
                }))
                .child("Xóa phiên");
        }

        let footer = div()
            .px(px(14.0))
            .py(px(10.0))
            .border_t_1()
            .border_color(p.border_hairline)
            .rounded_b(px(11.0))
            .bg(p.bg_card)
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(
                div()
                    .id("delete-session-cancel-btn")
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(p.bg_hover)
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_active_modal(window, cx);
                    }))
                    .child("Hủy"),
            )
            .child(confirm_btn);

        div()
            .id("delete-session-modal")
            .w(px(440.0))
            .max_w_full()
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(body)
            .child(footer)
    }
}

impl AgentDeskView {
    fn sync_all_input_themes(&self, p: &theme::ThemeTokens, cx: &mut Context<Self>) {
        let input_theme = crate::composer::ComposerTheme::from_tokens(p);
        for input in [
            &self.composer,
            &self.wizard_input,
            &self.spotlight_input,
            &self.rename_input,
            &self.label_name_input,
            &self.group_name_input,
            &self.quote_edit_input,
            &self.wf_checkpoint_note_input,
            &self.feat_title_input,
            &self.feat_req_input,
            &self.feat_task_title_input,
            &self.feat_task_desc_input,
            &self.feat_checkpoint_note_input,
            &self.wf_tpl_name_input,
            &self.wf_tpl_desc_input,
            &self.wf_run_name_input,
            &self.wf_run_session_title_input,
            &self.wf_run_input_title_input,
            &self.wf_run_input_desc_input,
            &self.wf_step_title_input,
            &self.wf_step_prompt_input,
            &self.wf_run_editor_workspace_input,
            &self.wf_attach_search_input,
            &self.aut_name_input,
            &self.aut_once_datetime_input,
            &self.aut_time_of_day_input,
            &self.aut_days_of_month_input,
            &self.aut_interval_minutes_input,
            &self.aut_skip_date_from_input,
            &self.aut_skip_date_to_input,
            &self.aut_prompt_input,
            &self.aut_input_title_input,
            &self.aut_input_desc_input,
            &self.script_name_input,
            &self.script_command_input,
            &self.script_timeout_input,
            &self.ra_pin_input,
            &self.ra_name_input,
            &self.ra_port_input,
            &self.ra_roots_input,
            &self.update_repo_input,
            &self.pm_create_name_input,
            &self.pm_create_parent_input,
            &self.pm_clone_url_input,
            &self.pm_clone_parent_input,
            &self.pm_clone_folder_input,
            &self.pm_clone_token_input,
            &self.pm_default_ws_input,
            &self.gf_comment_input,
            &self.gf_merge_message_input,
            &self.gf_branch_search_input,
            &self.gf_account_label_input,
            &self.gf_account_base_url_input,
            &self.gf_account_token_input,
            &self.gf_remote_query_input,
            &self.ext_search_input,
            &self.ext_name_input,
            &self.ext_title_input,
            &self.ext_desc_input,
            &self.ext_body_input,
            &self.ext_skills_input,
            &self.ext_kv_key_input,
            &self.ext_kv_val_input,
            &self.model_search_input,
        ] {
            input.update(cx, |view, _| view.set_theme(input_theme));
        }
        self.composer
            .update(cx, |view, _| view.set_borderless(true));
        self.model_search_input
            .update(cx, |view, _| view.set_borderless(true));
    }
}

impl Render for AgentDeskView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now_ms = now_epoch_ms();
        let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);
        self.sync_all_input_themes(p, cx);
        let surfaces = theme::content_surfaces(self.state.theme.mode, p);
        let window_w = f32::from(window.viewport_size().width);
        self.last_window_w = window_w;
        // Collapsed Sidebar hides Column 1 entirely; effective widths account
        // for the two 6px resize gutters when expanded (spec §4.5).
        let (sidebar_w, inbox_w, chat_w) = if self.state.sidebar_collapsed {
            self.state.shell_layout.effective_widths_collapsed(window_w)
        } else {
            self.state.shell_layout.effective_widths(window_w)
        };

        let mut root = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(surfaces.root_bg)
            .text_color(p.text_primary)
            .key_context("AgentDesk")
            .track_focus(self.focus_handle())
            .on_key_down(cx.listener(Self::on_root_key_down))
            .on_mouse_move(cx.listener(Self::on_root_mouse_move))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.clear_chat_text_selection(cx);
                    let any_composer_popover = this.composer_plus_menu_open
                        || this.composer_thread_menu_open
                        || this.composer_draft_project_menu_open
                        || this.state.agent_picker_open
                        || this.state.model_picker_open
                        || this.state.skill_picker_open
                        || this.state.workflows.attach_popover_open;
                    if any_composer_popover {
                        this.menu_nav_index = None;
                        this.handle_close_composer_pickers(cx);
                    }
                }),
            )
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
            .on_action(cx.listener(|this, _: &ReloadWorkspace, _, cx| this.reload(cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(cx.listener(|this, _: &ToggleRightPane, _, cx| {
                if this.state.new_session_draft.is_none() && this.state.active_session().is_some() {
                    this.toggle_right_pane(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSpotlight, window, cx| {
                this.toggle_spotlight_modal(window, cx);
            }))
            .on_action(|_: &CloseWindow, window, _| window.remove_window());

        if self.detached_session_id.is_some() {
            let show_voice_strip = crate::voice_state::col3_renders_voice_strip(&self.state);
            let voice_strip = show_voice_strip
                .then(|| self.render_voice_status_strip(true, cx))
                .flatten();
            let mut body = div()
                .relative()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .h_full()
                .flex()
                .flex_col()
                .bg(surfaces.col3_bg)
                .text_color(p.text_primary);
            if let Some(strip) = voice_strip {
                body = body.child(strip);
            }
            body = body.child(self.render_chat(now_ms, window_w, window, cx));
            root = root.child(body);
            root = root.child(self.render_bottom_bar(p, cx));

            if self.state.active_modal == ActiveModal::None {
                if self.state.new_session_draft.is_none()
                    && !matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. })
                    && let Some(sess) = self.state.active_session()
                    && let Some(hdr_popover) = self.render_header_popover(sess, window, cx)
                {
                    root = root.child(hdr_popover);
                }
                if let Some(sel) = self.chat_selection.clone()
                    && let Some(sel_popover) = self.render_chat_selection_popover(&sel, window, cx)
                {
                    root = root.child(sel_popover);
                }
            }

            if let Some(modal) = self.render_active_modal(window, cx) {
                root = root.child(modal);
            } else if let Some(attach_modal) = self.render_composer_attach_modal(window, cx) {
                root = root.child(attach_modal);
            }

            if let Some(lightbox) = self.state.image_lightbox.clone() {
                root = root.child(self.render_image_lightbox_overlay(&lightbox, window, cx));
            }
            return root;
        }

        root = root.child(self.render_top_bar(p, cx));
        if let Some(banner) = self.render_update_banner(p, cx) {
            root = root.child(banner);
        }
        let mut columns = div().flex().flex_row().flex_1().min_h(px(0.0)).w_full();

        let is_tool_screen = matches!(
            self.state.chat_view_mode,
            ChatViewMode::Workflows
                | ChatViewMode::PullRequests
                | ChatViewMode::Extensions
                | ChatViewMode::Features
        );

        // Column 1 — resizable sidebar (hidden on full-width tool screens).
        if !is_tool_screen
            && crate::motion::should_render_sidebar(
                self.state.sidebar_collapsed,
                &self.sidebar_transition,
            )
        {
            if self.sidebar_transition.is_animating() && self.column_drag.is_none() {
                let tr = self.sidebar_transition;
                let inner_w = match tr.phase {
                    crate::motion::SidebarTransitionPhase::Opening => tr.to_width,
                    crate::motion::SidebarTransitionPhase::Closing => tr.from_width,
                    crate::motion::SidebarTransitionPhase::Idle => sidebar_w,
                };
                let target_w = inner_w.max(1.0);
                let animated_sidebar = div()
                    .h_full()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .child(self.render_sidebar(inner_w, now_ms, cx))
                    .with_animation(
                        crate::motion::sidebar_animation_id(tr.generation),
                        crate::motion::layout_animation(),
                        move |el, delta| {
                            el.w(px(crate::motion::sidebar_anim_width(
                                tr.from_width,
                                tr.to_width,
                                delta,
                            )))
                            .opacity(
                                crate::motion::sidebar_content_opacity(
                                    tr.from_width,
                                    tr.to_width,
                                    target_w,
                                    delta,
                                ),
                            )
                        },
                    );
                columns = columns.child(animated_sidebar);
            } else {
                columns = columns.child(self.render_sidebar(sidebar_w, now_ms, cx));
                if !self.state.sidebar_collapsed {
                    columns = columns.child(
                        ui_kit::column_resize_handle(
                            "column-resize-sidebar",
                            self.column_drag
                                .is_some_and(|drag| drag.column == ResizeColumn::Sidebar),
                            p,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                                this.on_column_resize_down(ResizeColumn::Sidebar, event, cx);
                            }),
                        ),
                    );
                }
            }
        }

        let is_split_active = !is_tool_screen
            && self.state.new_session_draft.is_none()
            && self
                .state
                .split_workspace
                .layout_for_scope(&self.state.active_split_scope())
                .is_some_and(SplitWorkspaceLayout::is_split);
        let col3: AnyElement = if self.state.chat_view_mode == ChatViewMode::Workflows {
            self.render_workflows_view(now_ms, cx).into_any_element()
        } else if self.state.chat_view_mode == ChatViewMode::PullRequests {
            self.render_pull_requests_view(cx).into_any_element()
        } else if self.state.chat_view_mode == ChatViewMode::Extensions {
            self.render_extensions_view(cx).into_any_element()
        } else if self.state.chat_view_mode == ChatViewMode::Features {
            self.render_features_view(now_ms, cx).into_any_element()
        } else if is_split_active {
            self.render_split_workspace_grid(now_ms, window, cx)
        } else {
            self.render_chat(now_ms, chat_w, window, cx)
                .into_any_element()
        };

        // Column 2 — resizable inbox (hidden on full-width tool screens).
        if !is_tool_screen {
            columns = columns.child(self.render_inbox_panel(now_ms, inbox_w, p, &surfaces, cx));
            columns = columns.child(
                ui_kit::column_resize_handle(
                    "column-resize-inbox",
                    self.column_drag
                        .is_some_and(|drag| drag.column == ResizeColumn::Inbox),
                    p,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                        this.on_column_resize_down(ResizeColumn::Inbox, event, cx);
                    }),
                ),
            );
        }

        // Column 3 — fills the remaining width.
        let show_voice_strip = crate::voice_state::col3_renders_voice_strip(&self.state);
        let voice_strip = show_voice_strip
            .then(|| self.render_voice_status_strip(true, cx))
            .flatten();
        let col3_focused = self.focused_column == Some(crate::shell_layout::FocusedColumn::Chat);
        let col3_wrapped = if let Some(strip) = voice_strip {
            div()
                .relative()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex()
                .flex_col()
                .bg(surfaces.col3_bg)
                .text_color(p.text_primary)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        if this.focused_column.take().is_some()
                            || this.sidebar_nav_item.take().is_some()
                        {
                            cx.notify();
                        }
                    }),
                )
                .child(strip)
                .child(col3)
                .when(col3_focused, |el| el.child(ui_kit::column_focus_bar(p)))
        } else {
            div()
                .relative()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .bg(surfaces.col3_bg)
                .text_color(p.text_primary)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        if this.focused_column.take().is_some()
                            || this.sidebar_nav_item.take().is_some()
                        {
                            cx.notify();
                        }
                    }),
                )
                .child(col3)
                .when(col3_focused, |el| el.child(ui_kit::column_focus_bar(p)))
        };
        let mode_anim_id: &'static str = match self.state.chat_view_mode {
            ChatViewMode::Features => "anim-col3-features",
            ChatViewMode::Workflows => "anim-col3-workflows",
            ChatViewMode::PullRequests => "anim-col3-pull-requests",
            ChatViewMode::Extensions => "anim-col3-extensions",
            ChatViewMode::Chat | ChatViewMode::Diff | ChatViewMode::Subagent { .. } => {
                "anim-col3-chat"
            }
        };
        columns = columns.child(crate::motion::with_panel_enter(col3_wrapped, mode_anim_id));
        root = root.child(columns);
        root = root.child(self.render_bottom_bar(p, cx));

        // Floating overlays sit above the columns but below modals/lightbox.
        // Never render them over an open modal, even if state is stale.
        if self.state.active_modal == ActiveModal::None {
            if let Some(popover) = self.sidebar_popover.clone() {
                root = root.child(self.render_sidebar_popover(&popover, window, cx));
            }
            if self.inbox_view_switcher_open {
                root = root.child(self.render_inbox_view_switcher_popover(now_ms, window, cx));
            }
            if let Some(menu) = self.session_context_menu.clone() {
                root = root.child(self.render_session_context_menu(&menu, window, cx));
            }
            if let Some(pop) = self.session_lifecycle_popover.clone() {
                root = root.child(self.render_session_lifecycle_popover(&pop, window, cx));
            }
            if self.state.new_session_draft.is_none()
                && !matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. })
                && let Some(sess) = self.state.active_session()
                && let Some(hdr_popover) = self.render_header_popover(sess, window, cx)
            {
                root = root.child(hdr_popover);
            }
            if let Some(sel) = self.chat_selection.clone()
                && let Some(sel_popover) = self.render_chat_selection_popover(&sel, window, cx)
            {
                root = root.child(sel_popover);
            }
        }

        if self.state.chat_view_mode == ChatViewMode::Extensions
            && self.state.active_modal == ActiveModal::None
            && let Some(ext_modal) = self.render_ext_modal(cx)
        {
            root = root.child(ext_modal);
        }

        if let Some(modal) = self.render_active_modal(window, cx) {
            root = root.child(modal);
        } else if let Some(attach_modal) = self.render_composer_attach_modal(window, cx) {
            root = root.child(attach_modal);
        }

        // The image lightbox is an independent overlay rendered above any
        // modal / inline run editor.
        if let Some(lightbox) = self.state.image_lightbox.clone() {
            root = root.child(self.render_image_lightbox_overlay(&lightbox, window, cx));
        }

        root
    }
}

fn clamp_modal_dimension(existing: Option<gpui::Length>, viewport_max_px: f32) -> gpui::Length {
    match existing {
        Some(gpui::Length::Definite(gpui::DefiniteLength::Absolute(
            gpui::AbsoluteLength::Pixels(existing_px),
        ))) => px(f32::from(existing_px).min(viewport_max_px)).into(),
        Some(other) => other,
        None => px(viewport_max_px).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::models::{SessionLifecycleState, SessionStatus};
    use std::collections::HashSet;

    #[test]
    fn label_color_rgb_maps_all_eight_palette_colors_and_fallback() {
        let palette = [
            "blue", "red", "purple", "amber", "green", "teal", "pink", "slate",
        ];
        let mut seen = HashSet::new();
        for name in palette {
            let color = label_color_rgb(name);
            assert!(color <= 0x00ff_ffff, "{name} exceeded 24-bit RGB");
            assert!(seen.insert(color), "duplicate RGB for {name}");
        }
        assert_eq!(seen.len(), 8);
        assert_eq!(label_color_rgb(" Blue "), label_color_rgb("blue"));

        let fallback = label_color_rgb("unknown-color");
        assert!(fallback <= 0x00ff_ffff);
        assert_eq!(label_color_rgb(""), fallback);
        assert!(!seen.contains(&fallback));
    }

    #[test]
    fn status_badge_meta_returns_english_labels_and_distinct_colors() {
        let cases = [
            (SessionStatus::Running, "Running"),
            (SessionStatus::WaitingPermission, "Approval"),
            (SessionStatus::Idle, "Ready"),
            (SessionStatus::Error, "Error"),
        ];
        let mut colors = HashSet::new();
        for (status, expected_label) in cases {
            let (label, color) = status_badge_meta(&status);
            assert_eq!(label, expected_label);
            assert!(color <= 0x00ff_ffff);
            assert!(colors.insert(color), "duplicate status color for {label}");
        }
        assert_eq!(colors.len(), 4);
    }

    #[test]
    fn lifecycle_label_returns_all_four_english_labels_and_state_for_none() {
        assert_eq!(lifecycle_label(None), "State");
        assert_eq!(
            lifecycle_label(Some(SessionLifecycleState::Active)),
            "Active"
        );
        assert_eq!(
            lifecycle_label(Some(SessionLifecycleState::OnHold)),
            "On Hold"
        );
        assert_eq!(
            lifecycle_label(Some(SessionLifecycleState::Complete)),
            "Complete"
        );
        assert_eq!(
            lifecycle_label(Some(SessionLifecycleState::Dropped)),
            "Dropped"
        );
        assert_eq!(lifecycle_api_value(None), "");
        assert_eq!(
            lifecycle_api_value(Some(SessionLifecycleState::Active)),
            "active"
        );
    }

    #[test]
    fn tool_summary_text_formats_and_truncates_vietnamese_utf8_safely() {
        assert_eq!(tool_summary_text("read_file", ""), "[Tool] read_file");
        assert_eq!(
            tool_summary_text("read_file", "  \n\t "),
            "[Tool] read_file"
        );
        assert_eq!(
            tool_summary_text("read_file", r#"{"Path":"/tmp/main.rs"}"#),
            r#"[Tool] read_file — {"Path":"/tmp/main.rs"}"#
        );
        assert_eq!(
            tool_summary_text("run_command", "{\n  \"cmd\":  \"cargo test\"\n}"),
            r#"[Tool] run_command — { "cmd": "cargo test" }"#
        );

        // Multi-byte Vietnamese text crossing typical byte-slicing boundary (80 bytes vs 80 chars).
        let vietnamese_long = format!(
            r#"{{"query":"Kiểm tra tiếng Việt có dấu ă â đ ê ô ơ ư {}"}}"#,
            "ệ".repeat(60)
        );
        let summary = tool_summary_text("search_docs", &vietnamese_long);
        assert!(summary.starts_with("[Tool] search_docs — "));
        assert!(summary.ends_with('…'));
        assert!(summary.chars().count() < vietnamese_long.chars().count() + 25);

        // Boundary check: multi-byte char sitting right at the truncation limit stays intact.
        let boundary = format!("{}ệưxyz", "a".repeat(78));
        let boundary_summary = tool_summary_text("grep", &boundary);
        assert!(boundary_summary.ends_with("ệư…"));
        assert!(!boundary_summary.contains("xyz"));
    }

    #[test]
    fn subtitle_role_and_attachment_helpers_handle_empty_fields() {
        let full = Session {
            project_name: "agent-desk".into(),
            agent_type: agent_desk_core::models::AgentType::Cursor,
            model: "grok-4".into(),
            ..Default::default()
        };
        assert_eq!(session_subtitle(&full), "agent-desk · Grok Build · grok-4");

        let minimal = Session {
            agent_type: agent_desk_core::models::AgentType::Antigravity,
            ..Default::default()
        };
        assert_eq!(session_subtitle(&minimal), "Antigravity");

        assert_eq!(role_display_name("USER"), "You");
        assert_eq!(role_display_name("assistant"), "Assistant");
        assert_eq!(role_display_name("system"), "System");
        assert_eq!(role_display_name(""), "Message");

        assert_eq!(
            attachment_display_name(&PromptAttachment {
                name: "spec.md".into(),
                rel_path: "docs/spec.md".into(),
                ..Default::default()
            }),
            "spec.md"
        );
        assert_eq!(
            attachment_display_name(&PromptAttachment {
                rel_path: "docs/spec.md".into(),
                ..Default::default()
            }),
            "docs/spec.md"
        );
        assert_eq!(
            attachment_display_name(&PromptAttachment::default()),
            "attachment"
        );
    }

    #[test]
    fn agent_desk_actions_have_distinct_names_under_namespace() {
        use gpui::Action;

        let names = [
            Quit::name_for_type(),
            CloseWindow::name_for_type(),
            ReloadWorkspace::name_for_type(),
            ToggleSidebar::name_for_type(),
            ToggleRightPane::name_for_type(),
            ToggleSpotlight::name_for_type(),
        ];
        let unique: HashSet<&str> = names.into_iter().collect();
        assert_eq!(unique.len(), 6);
        for name in names {
            assert!(
                name.starts_with("agent_desk::"),
                "unexpected action namespace in {name}"
            );
        }
    }

    #[test]
    fn chat_empty_state_text_distinguishes_message_load_errors() {
        assert_eq!(
            chat_empty_state_text(None),
            "No messages in this session yet."
        );
        assert_eq!(
            chat_empty_state_text(Some("Không thể tải workspace: SQLite error: corrupt")),
            "No messages in this session yet."
        );
        assert_eq!(
            chat_empty_state_text(Some(
                "Không thể tải tin nhắn: SQLite error: database is malformed"
            )),
            "Failed to load message history."
        );
    }

    #[test]
    fn format_warnings_summary_caps_at_three_warnings() {
        assert_eq!(format_warnings_summary(&[]), None);
        assert_eq!(
            format_warnings_summary(&["w1".into()]),
            Some("w1".to_string())
        );
        assert_eq!(
            format_warnings_summary(&["w1".into(), "w2".into(), "w3".into()]),
            Some("w1 • w2 • w3".to_string())
        );
        assert_eq!(
            format_warnings_summary(&[
                "w1".into(),
                "w2".into(),
                "w3".into(),
                "w4".into(),
                "w5".into(),
            ]),
            Some("w1 • w2 • w3 (+2 cảnh báo khác)".to_string())
        );
    }

    #[test]
    fn reload_workspace_state_preserves_workspace_error_when_hub_is_corrupt() {
        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(
            std::env::temp_dir().join(format!("agent-desk-view-reload-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&dir.0);
        let paths = WorkspacePaths::from_home(&dir.0);
        std::fs::create_dir_all(paths.hub_db.parent().unwrap()).unwrap();

        let mut state = WorkspaceState::new(agent_desk_core::models::WorkspaceSnapshot {
            sessions: vec![Session {
                id: "s1".into(),
                agent_type: agent_desk_core::models::AgentType::Cursor,
                title: "Session 1".into(),
                ..Default::default()
            }],
            ..Default::default()
        });
        assert_eq!(state.selected_session_id.as_deref(), Some("s1"));
        assert!(!state.messages_by_session.contains_key("s1"));

        // Corrupt hub.db so both load_workspace_snapshot and load_hub_messages fail.
        std::fs::write(&paths.hub_db, b"not a sqlite file").unwrap();

        reload_workspace_state(&paths, &mut state, 1_796_816_200_000);
        let err = state
            .load_error
            .as_deref()
            .expect("expected workspace reload error");
        assert!(
            err.starts_with("Không thể tải workspace:"),
            "expected workspace error to be preserved, got: {err}"
        );
    }

    #[test]
    fn composer_disabled_hint_returns_none_when_editable_and_distinct_hints_for_disabled_reasons() {
        use crate::state::ComposerEligibility;

        assert_eq!(composer_disabled_hint(&ComposerEligibility::Enabled), None);
        assert_eq!(
            composer_disabled_hint(&ComposerEligibility::QueueWhileBusy),
            None
        );

        let disabled_cases = [
            ComposerEligibility::DisabledNonAntigravity,
            ComposerEligibility::DisabledWorkflowLocked,
            ComposerEligibility::DisabledNoWorkspacePath,
            ComposerEligibility::DisabledCreatingSession,
        ];
        let mut seen = HashSet::new();
        for reason in disabled_cases {
            let hint = composer_disabled_hint(&reason)
                .unwrap_or_else(|| panic!("expected hint for {reason:?}"));
            assert!(!hint.trim().is_empty(), "empty hint for {reason:?}");
            assert!(seen.insert(hint), "duplicate hint for {reason:?}: {hint}");
        }
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn composer_placeholder_for_eligibility_returns_expected_english_prompts() {
        use crate::state::ComposerEligibility;

        assert_eq!(
            composer_placeholder_for_eligibility(&ComposerEligibility::Enabled),
            "Message Antigravity... (Enter to send, Shift+Enter for newline)"
        );
        assert_eq!(
            composer_placeholder_for_eligibility(&ComposerEligibility::QueueWhileBusy),
            "Session is running — type a message to queue it next..."
        );

        for reason in [
            ComposerEligibility::DisabledNonAntigravity,
            ComposerEligibility::DisabledWorkflowLocked,
            ComposerEligibility::DisabledNoWorkspacePath,
            ComposerEligibility::DisabledCreatingSession,
        ] {
            assert_eq!(
                Some(composer_placeholder_for_eligibility(&reason)),
                composer_disabled_hint(&reason)
            );
        }

        assert_eq!(
            composer_placeholder(
                None,
                Some(AgentType::OpenCode),
                &ComposerEligibility::Enabled
            ),
            "Message OpenCode... (Enter to send, Shift+Enter for newline)"
        );
        assert_eq!(
            composer_placeholder(None, Some(AgentType::Codex), &ComposerEligibility::Enabled),
            "Message Codex... (Enter to send, Shift+Enter for newline)"
        );
        assert_eq!(
            composer_placeholder(None, Some(AgentType::Cline), &ComposerEligibility::Enabled),
            "Message Cline... (Enter to send, Shift+Enter for newline)"
        );
        assert_eq!(
            composer_placeholder(None, Some(AgentType::Cursor), &ComposerEligibility::Enabled),
            "Message Grok Build... (Enter to send, Shift+Enter for newline)"
        );
        assert_eq!(
            composer_placeholder(None, Some(AgentType::Devin), &ComposerEligibility::Enabled),
            "Message Devin... (Enter to send, Shift+Enter for newline)"
        );
        assert_eq!(
            composer_placeholder(
                Some(AgentType::Codex),
                Some(AgentType::OpenCode),
                &ComposerEligibility::Enabled
            ),
            "Prompt for new Codex session... (Enter to send, Shift+Enter for newline)"
        );
    }

    #[test]
    fn new_session_header_subtitle_formats_project_and_workspace_path() {
        use crate::state::NewSessionDraft;

        let full = NewSessionDraft {
            project_name: "agent-desk".into(),
            workspace_path: "/Users/dev/agent-desk".into(),
            submitting: false,
            ..NewSessionDraft::default()
        };
        assert_eq!(
            new_session_header_subtitle(&full),
            "agent-desk · /Users/dev/agent-desk"
        );

        let path_only = NewSessionDraft {
            project_name: "   ".into(),
            workspace_path: "/Users/dev/agent-desk".into(),
            submitting: false,
            ..NewSessionDraft::default()
        };
        assert_eq!(
            new_session_header_subtitle(&path_only),
            "/Users/dev/agent-desk"
        );

        let project_only = NewSessionDraft {
            project_name: "agent-desk".into(),
            workspace_path: " ".into(),
            submitting: false,
            ..NewSessionDraft::default()
        };
        assert_eq!(new_session_header_subtitle(&project_only), "agent-desk");

        let empty = NewSessionDraft {
            project_name: String::new(),
            workspace_path: String::new(),
            submitting: true,
            ..NewSessionDraft::default()
        };
        assert_eq!(new_session_header_subtitle(&empty), "Antigravity");
    }

    #[test]
    fn should_reset_chat_after_reload_detects_selection_and_row_changes() {
        let rows_a = vec![
            ChatRow::Message { message_index: 0 },
            ChatRow::Message { message_index: 1 },
        ];
        let rows_b = vec![
            ChatRow::Message { message_index: 0 },
            ChatRow::Message { message_index: 1 },
            ChatRow::Message { message_index: 2 },
        ];

        assert!(!should_reset_chat_after_reload(
            Some("s-b"),
            Some("s-b"),
            &rows_a,
            &rows_a
        ));
        assert!(should_reset_chat_after_reload(
            Some("s-b"),
            Some("s-c"),
            &rows_a,
            &rows_a
        ));
        assert!(should_reset_chat_after_reload(
            Some("s-b"),
            None,
            &rows_a,
            &[]
        ));
        assert!(should_reset_chat_after_reload(
            Some("s-b"),
            Some("s-b"),
            &rows_a,
            &rows_b
        ));
    }

    #[test]
    fn skill_workspace_paths_and_session_lookup_deduplicate_and_trim() {
        use agent_desk_core::models::{Project, WorkspaceSnapshot};

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![
                Project {
                    id: "p1".into(),
                    name: "alpha".into(),
                    path: " /ws/alpha ".into(),
                    ..Default::default()
                },
                Project {
                    id: "p2".into(),
                    name: "empty".into(),
                    path: "   ".into(),
                    ..Default::default()
                },
            ],
            sessions: vec![
                Session {
                    id: "s1".into(),
                    workspace_path: "/ws/alpha".into(),
                    ..Default::default()
                },
                Session {
                    id: "s2".into(),
                    workspace_path: "/ws/beta".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        state.synthetic_sessions.insert(
            "s3".into(),
            Session {
                id: "s3".into(),
                workspace_path: " /ws/gamma ".into(),
                ..Default::default()
            },
        );

        let paths = collect_skill_workspace_paths(&state);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/ws/alpha"),
                PathBuf::from("/ws/beta"),
                PathBuf::from("/ws/gamma"),
            ]
        );
        assert_eq!(
            find_session_workspace_path(&state, "s1").as_deref(),
            Some("/ws/alpha")
        );
        assert_eq!(
            find_session_workspace_path(&state, "s3").as_deref(),
            Some("/ws/gamma")
        );
        assert_eq!(find_session_workspace_path(&state, "missing"), None);
        assert_eq!(
            collapse_whitespace_single_line("  dòng 1\n\tdòng 2   xong "),
            "dòng 1 dòng 2 xong"
        );
    }

    #[test]
    fn submit_prompt_async_guard_uses_pre_await_model_and_fresh_workspace_and_bails_when_session_missing()
     {
        let mut s1 = Session {
            id: "s1".into(),
            project_name: "p1".into(),
            workspace_path: "/tmp/old-ws".into(),
            model: "model-s1-default".into(),
            updated_at_ms: 20,
            ..Default::default()
        };
        let s2 = Session {
            id: "s2".into(),
            project_name: "p2".into(),
            workspace_path: "/tmp/s2-ws".into(),
            model: "model-s2-default".into(),
            updated_at_ms: 10,
            ..Default::default()
        };
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1.clone(), s2.clone()],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("s1".to_string());
        state
            .selected_model_by_session
            .insert("s2".into(), "model-s2-selected".into());

        // Capture model pre-await while s1 is selected.
        let captured_model = capture_session_prompt_model(&state, "s1");
        assert_eq!(captured_model.as_deref(), Some("model-s1-default"));

        // During await, active selection moves to s2 and s1 moves to a new workspace path.
        state.select_session("s2".to_string());
        s1.workspace_path = "/tmp/moved-ws".into();
        state.replace_snapshot(WorkspaceSnapshot {
            sessions: vec![s1, s2],
            ..WorkspaceSnapshot::default()
        });

        assert_eq!(
            resolve_manual_prompt_dispatch_target(&state, "s1", captured_model.clone()),
            Some((
                "/tmp/moved-ws".to_string(),
                Some("model-s1-default".to_string()),
            ))
        );

        // If s1 vanishes during await, dispatch target must return None instead of using stale state.
        state.prune_deleted_session("s1");
        assert_eq!(
            resolve_manual_prompt_dispatch_target(&state, "s1", captured_model),
            None
        );
    }

    #[test]
    fn split_diff_path_splits_directory_prefix_and_filename() {
        assert_eq!(
            split_diff_path("crates/app/src/view.rs"),
            ("crates/app/src/", "view.rs")
        );
        assert_eq!(split_diff_path("Cargo.toml"), ("", "Cargo.toml"));
        assert_eq!(split_diff_path("a/b"), ("a/", "b"));
        assert_eq!(split_diff_path(""), ("", ""));
    }

    #[test]
    fn should_refresh_diff_after_acp_event_ignores_inactive_sessions_and_chat_mode() {
        // Refresh in Chat mode when active session completes or selection changes (for bottom bar stats).
        assert!(should_refresh_diff_after_acp_event(
            &ChatViewMode::Chat,
            Some("s1"),
            Some("s1"),
            Some("s1"),
        ));
        assert!(should_refresh_diff_after_acp_event(
            &ChatViewMode::Chat,
            Some("s1"),
            Some("s2"),
            None,
        ));
        // Still ignore inactive sessions and tool views.
        assert!(!should_refresh_diff_after_acp_event(
            &ChatViewMode::Chat,
            Some("s1"),
            Some("s1"),
            Some("s2"),
        ));
        assert!(!should_refresh_diff_after_acp_event(
            &ChatViewMode::Workflows,
            Some("s1"),
            Some("s1"),
            Some("s1"),
        ));

        // Inactive session TurnCompleted while viewing s1 -> false (preserves scroll).
        assert!(!should_refresh_diff_after_acp_event(
            &ChatViewMode::Diff,
            Some("s1"),
            Some("s1"),
            Some("s2"),
        ));

        // ProcessExited / background reload without selection change -> false (preserves scroll).
        assert!(!should_refresh_diff_after_acp_event(
            &ChatViewMode::Diff,
            Some("s1"),
            Some("s1"),
            None,
        ));

        // Neither selected nor changed -> false.
        assert!(!should_refresh_diff_after_acp_event(
            &ChatViewMode::Diff,
            None,
            None,
            None,
        ));

        // Active session TurnCompleted -> true.
        assert!(should_refresh_diff_after_acp_event(
            &ChatViewMode::Diff,
            Some("s1"),
            Some("s1"),
            Some("s1"),
        ));

        // Active selection changed (e.g. SessionCreated or snapshot reconciliation) -> true.
        assert!(should_refresh_diff_after_acp_event(
            &ChatViewMode::Diff,
            Some("s1"),
            Some("s2"),
            None,
        ));
        assert!(should_refresh_diff_after_acp_event(
            &ChatViewMode::Diff,
            Some("s1"),
            None,
            None,
        ));
    }

    #[test]
    fn should_load_diff_summary_for_mode_covers_chat_and_diff_without_draft() {
        assert!(should_load_diff_summary_for_mode(
            &ChatViewMode::Chat,
            false
        ));
        assert!(should_load_diff_summary_for_mode(
            &ChatViewMode::Diff,
            false
        ));
        assert!(!should_load_diff_summary_for_mode(
            &ChatViewMode::Chat,
            true
        ));
        assert!(!should_load_diff_summary_for_mode(
            &ChatViewMode::Diff,
            true
        ));
        assert!(!should_load_diff_summary_for_mode(
            &ChatViewMode::Workflows,
            false
        ));
        assert!(!should_load_diff_summary_for_mode(
            &ChatViewMode::PullRequests,
            false
        ));
        assert!(!should_load_diff_summary_for_mode(
            &ChatViewMode::Extensions,
            false
        ));
        assert!(!should_load_diff_summary_for_mode(
            &ChatViewMode::Features,
            false
        ));
        assert!(!should_load_diff_summary_for_mode(
            &ChatViewMode::Subagent {
                parent_session_id: "s1".to_string(),
                subagent_id: "sub1".to_string(),
            },
            false
        ));
    }

    #[test]
    fn auto_approve_label_helpers_format_all_scopes_and_inherited_badges() {
        use agent_desk_core::auto_approve::AutoApproveScope;

        assert_eq!(
            project_auto_approve_label("agent-desk", true),
            "agent-desk: Auto-Approve On"
        );
        assert_eq!(
            project_auto_approve_label("agent-desk", false),
            "agent-desk: Auto-Approve Off"
        );
        assert_eq!(project_auto_approve_label("   ", true), "Auto-Approve: On");
        let long_vn = "Dự án rất dài tiếng Việt có dấu ă â đ ê ô ơ ư";
        let compact = project_auto_approve_label(long_vn, true);
        assert!(compact.ends_with("…: Auto-Approve On"));

        assert_eq!(
            session_auto_approve_badge(true, Some(AutoApproveScope::Session)),
            "Auto-Approve: On"
        );
        assert_eq!(
            session_auto_approve_badge(true, Some(AutoApproveScope::Global)),
            "Auto-Approve: On"
        );
        assert_eq!(
            session_auto_approve_badge(false, Some(AutoApproveScope::Global)),
            "Auto-Approve · Global"
        );
        assert_eq!(
            session_auto_approve_badge(false, Some(AutoApproveScope::Project)),
            "Auto-Approve · Project"
        );
        assert_eq!(session_auto_approve_badge(false, None), "Auto-Approve: Off");
    }

    #[test]
    fn label_usage_count_and_metadata_error_helpers() {
        use agent_desk_core::metadata::MetadataError;
        use agent_desk_core::models::{CoreError, WorkspaceSnapshot};

        let s1 = Session {
            id: "s1".into(),
            label_ids: vec!["lbl-a".into(), "lbl-b".into(), "lbl-a".into()],
            ..Default::default()
        };
        let s2 = Session {
            id: "s2".into(),
            label_ids: vec!["lbl-a".into(), "lbl-a".into()],
            ..Default::default()
        };
        let s_synth_dup = Session {
            id: "s1".into(),
            label_ids: vec!["lbl-a".into(), "lbl-c".into()],
            ..Default::default()
        };
        let s_synth_only = Session {
            id: "s-synth".into(),
            label_ids: vec!["lbl-b".into(), "lbl-c".into()],
            ..Default::default()
        };

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1, s2],
            ..Default::default()
        });
        state.synthetic_sessions.insert("s1".into(), s_synth_dup);
        state
            .synthetic_sessions
            .insert("s-synth".into(), s_synth_only);

        let counts = label_usage_counts(&state);
        assert_eq!(counts.get("lbl-a").copied().unwrap_or(0), 2);
        assert_eq!(counts.get("lbl-b").copied().unwrap_or(0), 1);
        assert_eq!(counts.get("lbl-c").copied().unwrap_or(0), 2);
        assert_eq!(counts.get("lbl-missing").copied().unwrap_or(0), 0);

        let active_msg = format_metadata_error(&MetadataError::Conflict {
            code: "session_active",
            message: "session active".into(),
        });
        assert!(active_msg.contains("đang chạy") || active_msg.contains("chờ duyệt"));

        let queue_msg = format_metadata_error(&MetadataError::Conflict {
            code: "session_has_queue",
            message: "has queue".into(),
        });
        assert!(queue_msg.contains("hàng chờ"));

        let dup_msg = format_metadata_error(&MetadataError::Conflict {
            code: "duplicate_label",
            message: "dup".into(),
        });
        assert!(dup_msg.contains("đã tồn tại"));

        let too_many_msg = format_metadata_error(&MetadataError::InvalidInput {
            code: "too_many_labels",
            message: "too many".into(),
        });
        assert!(too_many_msg.contains("10"));

        let core_msg =
            format_metadata_error(&MetadataError::Core(CoreError::Sqlite("boom".into())));
        assert!(core_msg.contains("boom"));
    }

    #[test]
    fn reload_workspace_state_applies_state_db_overrides_and_tombstones() {
        use agent_desk_core::metadata::{
            create_label, delete_session, set_session_labels, set_session_pin, set_session_title,
        };
        use agent_desk_core::settings_store::default_state_db_path;

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "agent-desk-view-state-overrides-{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        let paths = WorkspacePaths::from_home(&dir.0);
        std::fs::create_dir_all(paths.hub_db.parent().unwrap()).unwrap();

        {
            let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
            hub_store
                .set_kv(
                    "session",
                    "s1",
                    r#"{"id":"s1","agentType":"opencode","workspacePath":"/tmp/repo","projectName":"Repo","title":"Old Title","updatedAt":1000}"#,
                )
                .unwrap();
            hub_store
                .set_kv(
                    "session",
                    "s2",
                    r#"{"id":"s2","agentType":"opencode","workspacePath":"/tmp/repo","projectName":"Repo","title":"To Delete","updatedAt":900}"#,
                )
                .unwrap();
        }

        let state_store = SettingsStore::open(default_state_db_path(&dir.0)).unwrap();
        let lbl = create_label(&state_store, &paths, "Ưu tiên", Some("amber"), 10_000).unwrap();
        set_session_title(&state_store, "s1", "Tiêu đề mới từ state.db").unwrap();
        set_session_pin(&state_store, "s1", true, None, 20_000).unwrap();
        set_session_labels(&state_store, &paths, "s1", std::slice::from_ref(&lbl.id)).unwrap();
        delete_session(&state_store, "s2", false, 30_000).unwrap();
        delete_session(&state_store, "s-synth-del", false, 30_000).unwrap();

        let mut state = WorkspaceState::new(Default::default());
        state.synthetic_sessions.insert(
            "s-synth-keep".into(),
            Session {
                id: "s-synth-keep".into(),
                title: "Synth Base".into(),
                updated_at_ms: 500,
                ..Default::default()
            },
        );
        state.synthetic_sessions.insert(
            "s-synth-del".into(),
            Session {
                id: "s-synth-del".into(),
                title: "Synth Deleted".into(),
                updated_at_ms: 400,
                ..Default::default()
            },
        );
        set_session_title(&state_store, "s-synth-keep", "Synth Override").unwrap();

        reload_workspace_state_with_store(&paths, Some(&state_store), &mut state, 50_000);

        assert_eq!(state.load_error, None);
        assert_eq!(state.snapshot.labels, vec![lbl.clone()]);
        assert!(!state.snapshot.sessions.iter().any(|s| s.id == "s2"));
        assert!(
            !state
                .snapshot
                .sessions
                .iter()
                .any(|s| s.id == "s-synth-del")
        );
        assert!(!state.synthetic_sessions.contains_key("s-synth-del"));

        let s1 = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s1")
            .expect("s1 present");
        assert_eq!(s1.title, "Tiêu đề mới từ state.db");
        assert_eq!(s1.pinned_at_ms, Some(20_000));
        assert_eq!(s1.label_ids, vec![lbl.id]);

        let synth_keep = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s-synth-keep")
            .expect("synthetic session present");
        assert_eq!(synth_keep.title, "Synth Override");
    }

    #[test]
    fn root_escape_guard_defers_while_focused_composer_is_composing_ime() {
        assert!(should_handle_root_escape(false));
        assert!(!should_handle_root_escape(true));

        let mut composer = crate::composer::ComposerState::default();
        assert!(!composer.is_composing_ime());
        assert!(should_handle_root_escape(composer.is_composing_ime()));

        composer.replace_and_mark_text_in_range_utf16(None, "tie", Some(3..3));
        assert!(composer.is_composing_ime());
        assert!(!should_handle_root_escape(composer.is_composing_ime()));

        composer.unmark_text();
        assert!(!composer.is_composing_ime());
        assert!(should_handle_root_escape(composer.is_composing_ime()));
    }

    #[test]
    fn metadata_diff_refresh_covers_active_move_invalidation_and_delete_selection_switch() {
        assert!(should_refresh_diff_after_metadata_mutation(
            &ChatViewMode::Chat,
            false,
            Some("s1"),
            Some("s2"),
            Some("s1"),
        ));
        assert!(!should_refresh_diff_after_metadata_mutation(
            &ChatViewMode::Workflows,
            false,
            Some("s1"),
            Some("s2"),
            Some("s1"),
        ));
        assert!(!should_refresh_diff_after_metadata_mutation(
            &ChatViewMode::Diff,
            true,
            Some("s1"),
            Some("s2"),
            Some("s1"),
        ));
        assert!(!should_refresh_diff_after_metadata_mutation(
            &ChatViewMode::Diff,
            false,
            Some("s1"),
            Some("s1"),
            Some("s2"),
        ));

        // Active move invalidation: selection stays on s1, invalidated_session_id == Some("s1").
        assert!(should_refresh_diff_after_metadata_mutation(
            &ChatViewMode::Diff,
            false,
            Some("s1"),
            Some("s1"),
            Some("s1"),
        ));

        // Active delete: prev_selected_id was s1 before prune_deleted_session switched to s2.
        assert!(should_refresh_diff_after_metadata_mutation(
            &ChatViewMode::Diff,
            false,
            Some("s1"),
            Some("s2"),
            Some("s1"),
        ));
        assert!(should_refresh_diff_after_metadata_mutation(
            &ChatViewMode::Diff,
            false,
            Some("s1"),
            None,
            Some("s1"),
        ));

        // State transition checks with WorkspaceState in ChatViewMode::Diff.
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![
                Session {
                    id: "s1".into(),
                    title: "One".into(),
                    updated_at_ms: 200,
                    ..Default::default()
                },
                Session {
                    id: "s2".into(),
                    title: "Two".into(),
                    updated_at_ms: 100,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        state.selected_session_id = Some("s1".into());
        state.chat_view_mode = ChatViewMode::Diff;

        let gen_s1 = state.begin_diff_summary_load("s1");
        assert!(state.apply_diff_summary_result(
            "s1",
            gen_s1,
            Ok(agent_desk_core::gitdiff::SessionDiffSummary {
                session_id: "s1".into(),
                workspace_path: "/ws/alpha".into(),
                repo_root: "/ws/alpha".into(),
                branch: "main".into(),
                source: agent_desk_core::gitdiff::DiffSource::WorkingTree,
                committed_range: None,
                is_git_repo: true,
                has_task_filter: false,
                total_files: 0,
                truncated: false,
                total_additions: 0,
                total_deletions: 0,
                files: Vec::new(),
            }),
        ));
        assert!(
            state
                .diff_by_session
                .get("s1")
                .is_some_and(|d| d.summary.is_some())
        );

        // Move project invalidates s1's cached diff while selected_session_id stays s1.
        state.invalidate_session_diff("s1");
        assert!(
            state
                .diff_by_session
                .get("s1")
                .is_some_and(|d| d.summary.is_none())
        );
        assert!(should_refresh_diff_after_metadata_mutation(
            &state.chat_view_mode,
            state.new_session_draft.is_some(),
            state.selected_session_id.as_deref(),
            state.selected_session_id.as_deref(),
            Some("s1"),
        ));

        // Delete active session s1: capture prev_selected_id before prune_deleted_session.
        let prev_selected_id = state.selected_session_id.clone();
        state.prune_deleted_session("s1");
        assert_eq!(state.selected_session_id.as_deref(), Some("s2"));
        assert!(should_refresh_diff_after_metadata_mutation(
            &state.chat_view_mode,
            state.new_session_draft.is_some(),
            prev_selected_id.as_deref(),
            state.selected_session_id.as_deref(),
            Some("s1"),
        ));
    }

    #[test]
    fn format_metadata_error_covers_group_parent_and_branch_codes() {
        use agent_desk_core::metadata::MetadataError;

        let cases = [
            (
                MetadataError::InvalidInput {
                    code: "invalid_group",
                    message: "raw invalid_group".into(),
                },
                "nhóm",
            ),
            (
                MetadataError::Conflict {
                    code: "duplicate_group",
                    message: "raw duplicate_group".into(),
                },
                "tồn tại",
            ),
            (
                MetadataError::NotFound {
                    code: "group_not_found",
                    message: "raw group_not_found".into(),
                },
                "nhóm",
            ),
            (
                MetadataError::InvalidInput {
                    code: "session_project_mismatch",
                    message: "raw session_project_mismatch".into(),
                },
                "dự án",
            ),
            (
                MetadataError::InvalidInput {
                    code: "invalid_session_parent",
                    message: "raw invalid_session_parent".into(),
                },
                "cha",
            ),
            (
                MetadataError::InvalidInput {
                    code: "empty_branch_snapshot",
                    message: "raw empty_branch_snapshot".into(),
                },
                "rẽ nhánh",
            ),
            (
                MetadataError::InvalidInput {
                    code: "unsupported_agent",
                    message: "raw unsupported_agent".into(),
                },
                "Antigravity",
            ),
            (
                MetadataError::Conflict {
                    code: "session_in_workflow",
                    message: "raw session_in_workflow".into(),
                },
                "workflow",
            ),
            (
                MetadataError::Conflict {
                    code: "session_locked_by_workflow",
                    message: "raw session_locked_by_workflow".into(),
                },
                "Tạm dừng workflow",
            ),
        ];

        for (err, expected_substr) in cases {
            let formatted = format_metadata_error(&err);
            assert!(
                !formatted.starts_with("raw "),
                "expected Vietnamese mapping for {:?}, got '{formatted}'",
                err.code()
            );
            assert!(
                formatted
                    .to_lowercase()
                    .contains(&expected_substr.to_lowercase()),
                "expected '{expected_substr}' in '{formatted}' for {:?}",
                err.code()
            );
        }
    }

    #[test]
    fn group_usage_count_counts_root_sessions_and_branch_preview_truncates_utf8_safely() {
        use agent_desk_core::models::WorkspaceSnapshot;

        let root_overridden = Session {
            id: "r1".into(),
            group_id: "grp-a".into(),
            ..Default::default()
        };
        let root_a = Session {
            id: "r2".into(),
            group_id: "grp-a".into(),
            ..Default::default()
        };
        let child_with_group = Session {
            id: "c1".into(),
            parent_session_id: "r2".into(),
            group_id: "grp-a".into(),
            ..Default::default()
        };
        let synth_override_r1 = Session {
            id: "r1".into(),
            group_id: "grp-b".into(),
            ..Default::default()
        };
        let synth_root_b = Session {
            id: "r3".into(),
            group_id: "grp-b".into(),
            ..Default::default()
        };

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![root_overridden, root_a, child_with_group],
            ..Default::default()
        });
        state
            .synthetic_sessions
            .insert("r1".into(), synth_override_r1);
        state.synthetic_sessions.insert("r3".into(), synth_root_b);

        let counts = group_usage_counts(&state);
        assert_eq!(counts.get("grp-a").copied().unwrap_or(0), 1);
        assert_eq!(counts.get("grp-b").copied().unwrap_or(0), 2);
        assert_eq!(counts.get("grp-missing").copied().unwrap_or(0), 0);

        let long_vn = ChatMessage {
            id: "m1".into(),
            content: "[AGENT_MANAGER_HANDOFF_START]\ninternal\n[AGENT_MANAGER_HANDOFF_END]\n\nĐây là đoạn hội thoại tiếng Việt rất dài về kiến trúc GPUI, xử lý trạng thái bất đồng bộ và cắt chuỗi UTF-8 nhiều byte 🚀 để kiểm tra không bao giờ panic khi tạo nhánh mới.".into(),
            ..Default::default()
        };
        let snippet = branch_preview_snippet(&long_vn);
        assert!(!snippet.contains("AGENT_MANAGER_HANDOFF_START"));
        assert!(snippet.ends_with('…'));
        assert!(snippet.chars().count() <= BRANCH_PREVIEW_MAX_CHARS + 1);
        assert!(snippet.contains("kiến trúc"));

        let tool_msg = ChatMessage {
            id: "m2".into(),
            tool_name: "read_file".into(),
            tool_args: r#"{"path":"src/main.rs"}"#.into(),
            ..Default::default()
        };
        let tool_snippet = branch_preview_snippet(&tool_msg);
        assert!(tool_snippet.contains("[Tool] read_file"));

        let empty_msg = ChatMessage {
            id: "m3".into(),
            ..Default::default()
        };
        assert_eq!(branch_preview_snippet(&empty_msg), "(empty message)");
    }

    #[test]
    fn branch_origin_banner_text_formats_title_and_fallback() {
        let origin = SessionBranchOrigin {
            source_session_id: "src-1".into(),
            source_session_title: "Thiết kế giao diện".into(),
            source_step_index: 4,
            snapshot_count: 5,
            created_at_ms: 1_000,
        };
        assert_eq!(
            branch_origin_banner_text(&origin),
            "Branched from Thiết kế giao diện (step #4, 5 messages)"
        );

        let fallback_origin = SessionBranchOrigin {
            source_session_id: "src-fallback".into(),
            source_session_title: "   ".into(),
            source_step_index: -1,
            snapshot_count: 2,
            created_at_ms: 2_000,
        };
        assert_eq!(
            branch_origin_banner_text(&fallback_origin),
            "Branched from src-fallback (step #-1, 2 messages)"
        );
    }

    #[test]
    fn session_created_hydration_loads_state_overrides_and_branch_snapshots_immediately() {
        use agent_desk_core::acp::AcpEvent;
        use agent_desk_core::metadata::save_session_branch_and_parent;
        use agent_desk_core::models::WorkspaceSnapshot;
        use agent_desk_core::settings_store::default_state_db_path;

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "agent-desk-view-branch-hydrate-{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        let paths = WorkspacePaths::from_home(&dir.0);
        std::fs::create_dir_all(paths.hub_db.parent().unwrap()).unwrap();
        let store = SettingsStore::open(default_state_db_path(&dir.0)).unwrap();

        let src_session = Session {
            id: "src-root".into(),
            agent_type: AgentType::Antigravity,
            workspace_path: dir.0.to_string_lossy().into_owned(),
            project_name: "Repo".into(),
            title: "Phiên gốc".into(),
            updated_at_ms: 1_000,
            ..Default::default()
        };
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![src_session],
            ..Default::default()
        });
        assert!(state.begin_branch_session_draft("src-root", 2, "Trích đoạn...".into(), 2));

        let source_msgs = vec![
            ChatMessage {
                id: "m1".into(),
                session_id: "src-root".into(),
                role: "user".into(),
                content: "Bước 1".into(),
                step_index: 1,
                ..Default::default()
            },
            ChatMessage {
                id: "m2".into(),
                session_id: "src-root".into(),
                role: "assistant".into(),
                content: "Bước 2".into(),
                step_index: 2,
                ..Default::default()
            },
        ];
        save_session_branch_and_parent(
            &store,
            "branch-1",
            "src-root",
            SessionBranchOrigin {
                source_session_id: "src-root".into(),
                source_session_title: "Phiên gốc".into(),
                source_step_index: 2,
                snapshot_count: 2,
                created_at_ms: 5_000,
            },
            &source_msgs,
            5_000,
        )
        .unwrap();

        let _effect = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "branch-1".into(),
                workspace_path: dir.0.to_string_lossy().into_owned(),
                project_name: "Repo".into(),
                prompt: "Thử hướng khác".into(),
                attachments: Vec::new(),
            },
            5_001,
        );
        hydrate_created_session_in(&paths, Some(&store), &mut state, "branch-1");

        assert_eq!(state.selected_session_id.as_deref(), Some("branch-1"));
        let active = state.active_session().expect("branched session active");
        assert_eq!(active.parent_session_id, "src-root");
        let origin = active
            .branch_origin
            .as_ref()
            .expect("branch_origin hydrated");
        assert_eq!(
            branch_origin_banner_text(origin),
            "Branched from Phiên gốc (step #2, 2 messages)"
        );

        let hydrated_msgs = state
            .messages_by_session
            .get("branch-1")
            .expect("branch snapshot messages hydrated immediately before transcript exists");
        assert_eq!(hydrated_msgs.len(), 2);
        assert!(hydrated_msgs.iter().all(|m| m.is_branch_context));
        assert_eq!(hydrated_msgs[0].step_index, -2);
        assert_eq!(hydrated_msgs[1].step_index, -1);

        let chat_rows = state.build_chat_rows();
        assert_eq!(
            chat_rows,
            vec![
                ChatRow::Message { message_index: 0 },
                ChatRow::Message { message_index: 1 },
                ChatRow::BranchDivider,
                ChatRow::StreamingTurn,
            ]
        );
    }

    #[test]
    fn root_escape_exits_subagent_mode_only_without_modals_popovers_or_ime() {
        let sub_mode = ChatViewMode::Subagent {
            parent_session_id: "p1".into(),
            subagent_id: "sub-1".into(),
        };

        assert_eq!(
            resolve_root_escape_action(
                true,
                &ActiveModal::Spotlight,
                true,
                ActiveHeaderPopover::Labels,
                &sub_mode,
            ),
            RootEscapeAction::Ignore
        );
        assert_eq!(
            resolve_root_escape_action(
                false,
                &ActiveModal::Spotlight,
                true,
                ActiveHeaderPopover::Labels,
                &sub_mode,
            ),
            RootEscapeAction::CloseModal
        );
        assert_eq!(
            resolve_root_escape_action(
                false,
                &ActiveModal::None,
                true,
                ActiveHeaderPopover::Labels,
                &sub_mode,
            ),
            RootEscapeAction::CancelInlineRename
        );
        assert_eq!(
            resolve_root_escape_action(
                false,
                &ActiveModal::None,
                false,
                ActiveHeaderPopover::Group,
                &sub_mode,
            ),
            RootEscapeAction::CloseHeaderPopover
        );
        assert_eq!(
            resolve_root_escape_action(
                false,
                &ActiveModal::None,
                false,
                ActiveHeaderPopover::None,
                &sub_mode,
            ),
            RootEscapeAction::CloseSubagent
        );
        assert_eq!(
            resolve_root_escape_action(
                false,
                &ActiveModal::None,
                false,
                ActiveHeaderPopover::None,
                &ChatViewMode::Chat,
            ),
            RootEscapeAction::None
        );
    }

    #[test]
    fn is_session_active_for_metadata_and_reload_stopped_sync_guard_active_subagents() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "agent-desk-view-subagent-reload-guard-{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        let paths = WorkspacePaths::from_home(&dir.0);
        std::fs::create_dir_all(paths.antigravity_summaries_db.parent().unwrap()).unwrap();
        std::fs::create_dir_all(paths.hub_db.parent().unwrap()).unwrap();

        let now_ms: i64 = 1_796_820_000_000;
        let sql = format!(
            "CREATE TABLE conversation_summaries (\
                conversation_id TEXT PRIMARY KEY,\
                title TEXT,\
                workspace_uris TEXT,\
                status TEXT,\
                project_id TEXT,\
                parent_conversation_id TEXT,\
                nesting_depth INTEGER,\
                not_fully_idle INTEGER,\
                killed INTEGER,\
                last_modified_time INTEGER\
            );\n\
            INSERT INTO conversation_summaries VALUES ('root-run', 'Phiên đang chạy subagent', '[\"file:///tmp/ws\"]', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 1, 0, {});\n\
            INSERT INTO conversation_summaries VALUES ('sub-run', 'Worker 1', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'root-run', 1, 0, 0, {});\n\
            INSERT INTO conversation_summaries VALUES ('root-perm', 'Phiên chờ duyệt subagent', '[\"file:///tmp/ws\"]', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 0, 0, {});\n\
            INSERT INTO conversation_summaries VALUES ('sub-idle', 'Worker 2', '[]', 'CASCADE_RUN_STATUS_IDLE', 'p1', 'root-perm', 1, 0, 0, {});\n",
            now_ms - 1_000,
            now_ms - 500,
            now_ms - 2_000,
            now_ms - 1_500,
        );
        let mut child = Command::new("sqlite3")
            .arg(&paths.antigravity_summaries_db)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("sqlite3 should spawn");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(sql.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "sqlite3 failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        reload_workspace_state_with_stopped(&paths, None, &mut state, None, now_ms);

        assert!(is_session_active_for_metadata(&state, "root-run"));
        assert!(!is_session_active_for_metadata(&state, "root-perm"));

        // Subagent pending permission blocks mutation on parent root-perm.
        state.apply_hook_permission_requested(PendingPermissionInfo {
            id: "hook-perm-sub-2".into(),
            session_id: "sub-idle".into(),
            parent_session_id: Some("root-perm".into()),
            subagent_name: Some("Worker 2".into()),
            tool_name: "run_command".into(),
            summary: "cargo test".into(),
            args_json: "{}".into(),
            questions: Vec::new(),
            created_at_ms: now_ms,
        });
        assert!(is_session_active_for_metadata(&state, "root-perm"));

        // Syncing active_stopped_subagents on reload stops sub-run and drops active guard on root-run.
        state.apply_hook_permission_resolved("hook-perm-sub-2");
        let stopped = HashMap::from([("sub-run".to_string(), now_ms + 500)]);
        reload_workspace_state_with_stopped(
            &paths,
            None,
            &mut state,
            Some(stopped),
            now_ms + 1_000,
        );

        assert!(!is_session_active_for_metadata(&state, "root-run"));
        assert!(!is_session_active_for_metadata(&state, "root-perm"));
        let root_run = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "root-run")
            .expect("root-run present");
        assert!(!root_run.waiting_subagents);
        assert_eq!(root_run.status, SessionStatus::Idle);
        assert_eq!(root_run.subagents[0].status, SessionStatus::Idle);
        assert_eq!(root_run.subagents[0].summary, "Đã dừng bởi người dùng");
    }

    #[test]
    fn inbox_subagent_badge_and_active_summary_format_correctly() {
        use agent_desk_core::models::SubagentInfo;

        let (waiting_label, waiting_color) = inbox_status_badge_meta(&SessionStatus::Running, true);
        let (running_label, running_color) =
            inbox_status_badge_meta(&SessionStatus::Running, false);
        assert_eq!(waiting_label, "Subagents");
        assert_eq!(running_label, "Running");
        assert_ne!(waiting_color, running_color);
        assert_eq!(
            inbox_status_badge_meta(&SessionStatus::WaitingPermission, true).0,
            "Approval"
        );

        assert_eq!(inbox_active_subagents_summary(&[]), None);

        let idle_only = vec![SubagentInfo {
            id: "s0".into(),
            name: "Hoàn tất".into(),
            status: SessionStatus::Idle,
            ..Default::default()
        }];
        assert_eq!(inbox_active_subagents_summary(&idle_only), None);

        let running_two = vec![
            SubagentInfo {
                id: "s1".into(),
                name: "Kiểm thử".into(),
                status: SessionStatus::Running,
                ..Default::default()
            },
            SubagentInfo {
                id: "s2".into(),
                name: "Đọc mã".into(),
                status: SessionStatus::Running,
                ..Default::default()
            },
        ];
        assert_eq!(
            inbox_active_subagents_summary(&running_two),
            Some(("Working: Kiểm thử, Đọc mã".to_string(), false))
        );

        let three_with_perm = vec![
            SubagentInfo {
                id: "s1".into(),
                name: "Cấp quyền".into(),
                status: SessionStatus::WaitingPermission,
                has_pending_permission: true,
                ..Default::default()
            },
            SubagentInfo {
                id: "s2".into(),
                name: "Phân tích".into(),
                status: SessionStatus::Running,
                ..Default::default()
            },
            SubagentInfo {
                id: "s3".into(),
                name: "Tổng hợp".into(),
                status: SessionStatus::Running,
                ..Default::default()
            },
        ];
        assert_eq!(
            inbox_active_subagents_summary(&three_with_perm),
            Some(("Working: Cấp quyền, Phân tích (+1)".to_string(), true))
        );
    }

    #[test]
    fn permission_subagent_attribution_and_view_target_respect_current_mode() {
        let parent_perm = PendingPermissionInfo {
            id: "p1".into(),
            session_id: "root-1".into(),
            parent_session_id: None,
            subagent_name: None,
            tool_name: "run_command".into(),
            summary: String::new(),
            args_json: String::new(),
            questions: Vec::new(),
            created_at_ms: 100,
        };
        assert_eq!(permission_subagent_badge_label(&parent_perm), None);
        assert_eq!(
            permission_view_subagent_target(&parent_perm, &ChatViewMode::Chat),
            None
        );

        let sub_perm = PendingPermissionInfo {
            id: "p2".into(),
            session_id: "sub-abc12345".into(),
            parent_session_id: Some("root-1".into()),
            subagent_name: Some("Codebase Researcher".into()),
            tool_name: "run_command".into(),
            summary: String::new(),
            args_json: String::new(),
            questions: Vec::new(),
            created_at_ms: 200,
        };
        assert_eq!(
            permission_subagent_badge_label(&sub_perm),
            Some("Subagent: Codebase Researcher".to_string())
        );
        assert_eq!(
            permission_view_subagent_target(&sub_perm, &ChatViewMode::Chat),
            Some(("root-1".to_string(), "sub-abc12345".to_string()))
        );
        assert_eq!(
            permission_view_subagent_target(
                &sub_perm,
                &ChatViewMode::Subagent {
                    parent_session_id: "root-1".into(),
                    subagent_id: "sub-other".into(),
                }
            ),
            Some(("root-1".to_string(), "sub-abc12345".to_string()))
        );
        assert_eq!(
            permission_view_subagent_target(
                &sub_perm,
                &ChatViewMode::Subagent {
                    parent_session_id: "root-1".into(),
                    subagent_id: "sub-abc12345".into(),
                }
            ),
            None
        );
    }

    #[test]
    fn optimistic_subagent_stop_clears_permissions_and_downgrades_parent_immediately() {
        use agent_desk_core::models::SubagentInfo;
        use agent_desk_core::workspace::WorkspaceSnapshotWithMeta;

        let parent = Session {
            id: "parent-1".into(),
            agent_type: AgentType::Antigravity,
            title: "Parent".into(),
            status: SessionStatus::Idle,
            subagents: vec![SubagentInfo {
                id: "sub-1".into(),
                parent_id: "parent-1".into(),
                name: "Tiếng Việt 🚀".into(),
                status: SessionStatus::Running,
                summary: "Working".into(),
                updated_at_ms: 1_000,
                ..Default::default()
            }],
            waiting_subagents: true,
            ..Default::default()
        };
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.replace_snapshot_with_meta(
            WorkspaceSnapshotWithMeta {
                snapshot: WorkspaceSnapshot {
                    sessions: vec![parent],
                    ..Default::default()
                },
                base_statuses: HashMap::from([("parent-1".to_string(), SessionStatus::Idle)]),
                waiting_subagents_hints: HashSet::from(["parent-1".to_string()]),
            },
            None,
            2_000,
        );
        state.apply_hook_permission_requested(PendingPermissionInfo {
            id: "hook-perm-sub-1".into(),
            session_id: "sub-1".into(),
            parent_session_id: Some("parent-1".into()),
            subagent_name: Some("Tiếng Việt 🚀".into()),
            tool_name: "run_command".into(),
            summary: "ls".into(),
            args_json: "{}".into(),
            questions: Vec::new(),
            created_at_ms: 2_100,
        });

        let parent_before = state.snapshot.sessions.first().unwrap();
        assert_eq!(
            state.effective_session_status(parent_before),
            SessionStatus::WaitingPermission
        );
        assert!(state.effective_waiting_subagents(parent_before));
        assert!(is_session_active_for_metadata(&state, "parent-1"));

        let removed = apply_optimistic_subagent_stop_to_state(&mut state, "sub-1", 2_500);
        assert_eq!(removed, vec!["hook-perm-sub-1".to_string()]);
        assert!(state.pending_permissions.is_empty());

        let parent_after = state.snapshot.sessions.first().unwrap();
        assert_eq!(
            state.effective_session_status(parent_after),
            SessionStatus::Idle
        );
        assert!(!state.effective_waiting_subagents(parent_after));
        assert!(!is_session_active_for_metadata(&state, "parent-1"));
        assert_eq!(parent_after.subagents[0].status, SessionStatus::Idle);
        assert_eq!(parent_after.subagents[0].summary, SUBAGENT_STOPPED_SUMMARY);

        // UTF-8 char-safe fallback display name on multibyte subagent IDs
        let fallback_name = subagent_display_name("đọc-mã-nguồn-123", None);
        assert_eq!(fallback_name, "Subagent #đọc-mã-n");
        assert_eq!(
            subagent_status_badge_meta(&SubagentInfo {
                status: SessionStatus::Idle,
                ..Default::default()
            })
            .0,
            "Idle"
        );
    }

    #[test]
    fn reconcile_subagent_cache_and_stop_error_rollback_preserve_live_state() {
        use agent_desk_core::models::SubagentInfo;
        use agent_desk_core::workspace::{SUBAGENT_STOP_GUARD_MS, WorkspaceSnapshotWithMeta};

        let running_sub = SubagentInfo {
            id: "sub-1".into(),
            parent_id: "parent-1".into(),
            name: "Worker".into(),
            status: SessionStatus::Running,
            summary: "Đang phân tích".into(),
            activity: "Đang đọc file".into(),
            updated_at_ms: 1_000,
            ..Default::default()
        };
        let parent = Session {
            id: "parent-1".into(),
            agent_type: AgentType::Antigravity,
            title: "Parent".into(),
            status: SessionStatus::Running,
            subagents: vec![running_sub.clone()],
            waiting_subagents: true,
            ..Default::default()
        };

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.replace_snapshot_with_meta(
            WorkspaceSnapshotWithMeta {
                snapshot: WorkspaceSnapshot {
                    sessions: vec![parent],
                    ..Default::default()
                },
                base_statuses: HashMap::from([("parent-1".to_string(), SessionStatus::Idle)]),
                waiting_subagents_hints: HashSet::new(),
            },
            None,
            2_000,
        );

        // 1. Live pending permission reconciles disk-loaded Idle SubagentInfo into WaitingPermission.
        state.apply_hook_permission_requested(PendingPermissionInfo {
            id: "hook-perm-sub-1".into(),
            session_id: "sub-1".into(),
            parent_session_id: Some("parent-1".into()),
            subagent_name: Some("Worker".into()),
            tool_name: "run_command".into(),
            summary: "cargo test".into(),
            args_json: "{}".into(),
            questions: Vec::new(),
            created_at_ms: 2_100,
        });
        let disk_idle = SubagentInfo {
            status: SessionStatus::Idle,
            activity: "stale".into(),
            ..running_sub.clone()
        };
        let reconciled_perm = reconcile_subagent_info_with_live_state(&state, disk_idle, 2_200);
        assert_eq!(reconciled_perm.status, SessionStatus::WaitingPermission);
        assert!(reconciled_perm.has_pending_permission);
        assert!(reconciled_perm.activity.is_empty());
        assert_eq!(reconciled_perm.summary, "Chờ duyệt: cargo test");

        // 2. Active stop guard reconciles disk-loaded Running SubagentInfo into Idle + stopped summary.
        state.apply_hook_permission_resolved("hook-perm-sub-1");
        state.stopped_subagents.insert("sub-1".into(), 2_300);
        let reconciled_stopped = reconcile_subagent_info_with_live_state(
            &state,
            running_sub.clone(),
            2_300 + SUBAGENT_STOP_GUARD_MS - 1,
        );
        assert_eq!(reconciled_stopped.status, SessionStatus::Idle);
        assert!(!reconciled_stopped.has_pending_permission);
        assert!(reconciled_stopped.activity.is_empty());
        assert_eq!(reconciled_stopped.summary, SUBAGENT_STOPPED_SUMMARY);

        // 3. Starting stop clears prior error/warning; failed stop rolls back stop guard & restores live state.
        state.stopped_subagents.clear();
        state.apply_subagent_overlays_to_snapshot(2_500);
        state.subagent_error = Some("stale warning".into());
        let mut cache = HashMap::from([("sub-1".to_string(), running_sub.clone())]);
        let mut is_warning = true;
        let mut from_stop = true;

        let (pre_stop_sub, _removed) = begin_stop_subagent_attempt(
            &mut state,
            &mut cache,
            &mut is_warning,
            &mut from_stop,
            "sub-1",
            3_000,
        );
        assert_eq!(state.subagent_error, None);
        assert!(!is_warning);
        assert!(!from_stop);
        assert_eq!(cache["sub-1"].status, SessionStatus::Idle);
        assert_eq!(cache["sub-1"].summary, SUBAGENT_STOPPED_SUMMARY);

        apply_stop_subagent_result(
            &mut state,
            &mut cache,
            &mut is_warning,
            &mut from_stop,
            "sub-1",
            pre_stop_sub,
            Err("session not found".to_string()),
            3_100,
        );
        assert!(!state.stopped_subagents.contains_key("sub-1"));
        assert!(!state.subagent_stopping_ids.contains("sub-1"));
        assert_eq!(state.subagent_error.as_deref(), Some("session not found"));
        assert!(!is_warning);
        assert!(from_stop);
        assert_eq!(cache["sub-1"].status, SessionStatus::Running);
        assert_eq!(cache["sub-1"].summary, "Đang phân tích");
        let parent_after_err = &state.snapshot.sessions[0];
        assert_eq!(parent_after_err.status, SessionStatus::Running);
        assert!(parent_after_err.waiting_subagents);
        assert_eq!(parent_after_err.subagents[0].status, SessionStatus::Running);
    }

    #[test]
    fn composer_attach_send_enabled_gates_on_eligibility_offline_and_in_flight() {
        assert!(composer_attach_send_enabled(
            ComposerEligibility::Enabled,
            true,
            false,
            false
        ));
        assert!(composer_attach_send_enabled(
            ComposerEligibility::QueueWhileBusy,
            true,
            false,
            false
        ));
        assert!(!composer_attach_send_enabled(
            ComposerEligibility::Enabled,
            false,
            false,
            false
        ));
        assert!(!composer_attach_send_enabled(
            ComposerEligibility::Enabled,
            true,
            true,
            false
        ));
        assert!(!composer_attach_send_enabled(
            ComposerEligibility::Enabled,
            true,
            false,
            true
        ));
        for disabled in [
            ComposerEligibility::DisabledNonAntigravity,
            ComposerEligibility::DisabledWorkflowLocked,
            ComposerEligibility::DisabledNoWorkspacePath,
            ComposerEligibility::DisabledCreatingSession,
        ] {
            assert!(!composer_attach_send_enabled(disabled, true, false, false));
        }
    }

    #[test]
    fn prepare_attach_start_run_handles_empty_prompt_draft_busy_and_rejects_locked_or_missing() {
        use agent_desk_core::workflow::{
            WorkflowRun, WorkflowSessionMode, WorkflowStepKind, WorkflowStepRun, WorkflowStepSpec,
            WorkflowStepStatus, WorkflowTemplate,
        };

        let tpl = WorkflowTemplate {
            id: "wft-attach".into(),
            name: "Review".into(),
            steps: vec![WorkflowStepSpec {
                id: "s1".into(),
                title: "Review".into(),
                kind: WorkflowStepKind::AgentPrompt,
                prompt: "Review diff".into(),
                session_mode: Some(WorkflowSessionMode::Continue),
                ..Default::default()
            }],
            ..Default::default()
        };
        let sess = Session {
            id: "s1".into(),
            node_id: "node-local".into(),
            agent_type: AgentType::Antigravity,
            workspace_path: "/tmp/proj-a".into(),
            project_name: "proj-a".into(),
            ..Default::default()
        };
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![sess],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("s1".into());
        state
            .workflows
            .set_attach(Some(WorkflowAttachDraft::from_template(&tpl)));

        // 1. Empty prompt on idle Antigravity session builds StartRunInput attached to s1.
        let input = prepare_attach_start_run(&state, "", &[])
            .expect("empty prompt with template attach should prepare");
        assert_eq!(input.attach_session_id, "s1");
        assert_eq!(input.name, "Review");
        assert_eq!(input.steps.len(), 1);
        assert_eq!(input.steps[0].prompt, "Review diff");

        // 2. Local turn active (QueueWhileBusy) still allows preparing attach run (engine waits turn).
        state.streaming_turns.insert(
            "s1".into(),
            StreamingTurn {
                user_prompt: "working".into(),
                assistant_text: String::new(),
                thinking_text: String::new(),
                activity: String::new(),
                started_at_ms: 1_000,
                attachments: Vec::new(),
                baseline_user_count: None,
                ..StreamingTurn::default()
            },
        );
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::QueueWhileBusy
        );
        let busy_input = prepare_attach_start_run(&state, "Follow up", &[])
            .expect("busy session allows attach dispatch");
        assert_eq!(busy_input.attach_session_id, "s1");
        assert_eq!(busy_input.steps.len(), 2);
        assert_eq!(busy_input.steps[0].prompt, "Follow up");
        state.streaming_turns.clear();

        // 3. New session draft clears attach_session_id and forces first step to New.
        state.new_session_draft = Some(NewSessionDraft {
            project_name: "proj-draft".into(),
            workspace_path: "/tmp/proj-draft".into(),
            group_id: Some("grp-draft".into()),
            ..Default::default()
        });
        let draft_input = prepare_attach_start_run(&state, "", &[])
            .expect("new_session_draft empty prompt prepares StartRunInput");
        assert!(draft_input.attach_session_id.is_empty());
        assert_eq!(draft_input.group_id, "grp-draft");
        assert_eq!(
            draft_input.steps[0].session_mode,
            Some(WorkflowSessionMode::New)
        );
        state.new_session_draft = None;

        // 4. Workflow-locked session rejects attach submit cleanly.
        use agent_desk_core::workflow::WorkflowRunStatus;
        state.replace_workflows(
            vec![tpl.clone()],
            vec![WorkflowRun {
                id: "wfr-lock".into(),
                status: WorkflowRunStatus::Running,
                current_step_index: 0,
                current_session_id: "s1".into(),
                steps: vec![WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "step-0".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Running,
                    session_id: "s1".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        );
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledWorkflowLocked
        );
        assert!(prepare_attach_start_run(&state, "Follow up", &[]).is_err());

        // 4b. Paused / WaitingCheckpoint workflow on selected session also disables attach and rejects submit.
        state.replace_workflows(
            vec![tpl.clone()],
            vec![WorkflowRun {
                id: "wfr-paused".into(),
                status: WorkflowRunStatus::Paused,
                attached_session_id: "s1".into(),
                ..Default::default()
            }],
        );
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
        assert!(is_workflow_attach_disabled(&state));
        assert!(prepare_attach_start_run(&state, "Follow up", &[]).is_err());

        // 5. Missing target / no workspace path returns error when eligibility check is bypassed
        // or no session exists.
        state.replace_workflows(vec![tpl], Vec::new());
        state.selected_session_id = None;
        assert!(prepare_attach_start_run(&state, "Do it", &[]).is_err());

        // 6. Custom attach with blank step and blank prompt fails validation.
        state.select_session("s1".into());
        state
            .workflows
            .set_attach(Some(WorkflowAttachDraft::from_custom()));
        let err = prepare_attach_start_run(&state, "", &[])
            .expect_err("blank custom attach with empty prompt must fail");
        assert!(err.contains("prompt"));
    }

    #[test]
    fn attach_dispatch_execute_start_run_blocking_supports_empty_prompt_busy_and_conflict() {
        use agent_desk_core::settings_store::SettingsStore;
        use agent_desk_core::workflow::{
            TemplateInput, WorkflowEngine, WorkflowEngineConfig, WorkflowSessionMode,
            WorkflowSessionRef, WorkflowSessionRunner, WorkflowStepKind, WorkflowStepSpec,
        };
        use std::sync::Mutex;

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TempDir(std::env::temp_dir().join(format!(
            "agent-desk-attach-dispatch-{}-{}",
            std::process::id(),
            now_epoch_ms()
        )));
        std::fs::create_dir_all(&dir.0).expect("temp dir");
        let ws_dir = dir.0.join("ws");
        std::fs::create_dir_all(&ws_dir).expect("ws dir");
        let ws_path = ws_dir.to_string_lossy().to_string();

        struct MockRunner {
            ws_path: String,
            busy_sessions: Mutex<HashSet<String>>,
            sent_prompts: Mutex<Vec<(String, String)>>,
        }
        impl WorkflowSessionRunner for MockRunner {
            fn validate_workspace_path(
                &self,
                raw_path: &str,
            ) -> Result<(String, String), WorkflowError> {
                Ok((raw_path.trim().to_string(), "ws".to_string()))
            }

            fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
                let busy = self.busy_sessions.lock().unwrap().contains(session_id);
                Some(WorkflowSessionRef {
                    id: session_id.to_string(),
                    workspace_path: self.ws_path.clone(),
                    project_name: "ws".into(),
                    title: "Session".into(),
                    agent_type: AgentType::Antigravity,
                    status: if busy {
                        SessionStatus::Running
                    } else {
                        SessionStatus::Idle
                    },
                    is_local_busy: busy,
                    ..Default::default()
                })
            }

            fn is_session_busy(&self, session_id: &str) -> bool {
                self.busy_sessions.lock().unwrap().contains(session_id)
            }

            fn extract_session_output(&self, _session_id: &str) -> String {
                String::new()
            }

            fn start_new_session(
                &self,
                _params: agent_desk_core::workflow::WorkflowStartSessionParams,
            ) -> Result<String, WorkflowError> {
                Ok("sess-created".into())
            }

            fn send_prompt(
                &self,
                params: agent_desk_core::workflow::WorkflowSendPromptParams,
            ) -> Result<(), WorkflowError> {
                self.busy_sessions
                    .lock()
                    .unwrap()
                    .insert(params.session_id.clone());
                self.sent_prompts
                    .lock()
                    .unwrap()
                    .push((params.session_id, params.prompt));
                Ok(())
            }

            fn stop_session(&self, _session_id: &str) -> bool {
                false
            }
        }

        let store = Arc::new(SettingsStore::open(dir.0.join("state.db")).expect("state store"));
        let runner = Arc::new(MockRunner {
            ws_path: ws_path.clone(),
            busy_sessions: Mutex::new(HashSet::from(["s-busy".to_string()])),
            sent_prompts: Mutex::new(Vec::new()),
        });
        let paths = WorkspacePaths::from_home(&dir.0);
        let engine = WorkflowEngine::new(WorkflowEngineConfig {
            paths,
            settings_store: Some(store),
            runner: Some(runner),
            notifier: None,
            node_id: "local".into(),
        });

        let tpl = engine
            .create_template(
                TemplateInput {
                    name: "Auto Review".into(),
                    steps: vec![WorkflowStepSpec {
                        id: "st-1".into(),
                        title: "Review".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Review latest changes".into(),
                        session_mode: Some(WorkflowSessionMode::Continue),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                1_700_000_000_000,
            )
            .expect("create workflow template");

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![
                Session {
                    id: "s-idle".into(),
                    agent_type: AgentType::Antigravity,
                    workspace_path: ws_path.clone(),
                    project_name: "ws".into(),
                    ..Default::default()
                },
                Session {
                    id: "s-busy".into(),
                    agent_type: AgentType::Antigravity,
                    workspace_path: ws_path,
                    project_name: "ws".into(),
                    ..Default::default()
                },
            ],
            ..WorkspaceSnapshot::default()
        });

        // 1. Empty prompt attach on idle session succeeds and creates 1 run.
        state.select_session("s-idle".into());
        state
            .workflows
            .set_attach(Some(WorkflowAttachDraft::from_template(&tpl)));
        let input = prepare_attach_start_run(&state, "", &[]).expect("prepare idle attach");
        let (run_id, _templates, runs) =
            execute_start_run_blocking(&engine, input, 1_700_000_000_000)
                .expect("start_run on idle session");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, run_id);
        assert_eq!(runs[0].attached_session_id, "s-idle");
        assert!(!runs[0].waiting_current_turn);

        // 2. Submitting a second run on the same active session returns session_in_workflow conflict.
        let conflict_input =
            prepare_attach_start_run(&state, "Again", &[]).expect("prepare duplicate attach");
        let err = execute_start_run_blocking(&engine, conflict_input, 1_700_000_001_000)
            .expect_err("duplicate active workflow on same session conflicts");
        assert_eq!(err.code(), Some("session_in_workflow"));
        assert!(should_refresh_workflows_on_error(&err));
        assert!(format_workflow_error(&err).contains("workflow chưa kết thúc"));

        // 3. Busy local session parks run with waiting_current_turn = true.
        state.select_session("s-busy".into());
        state.streaming_turns.insert(
            "s-busy".into(),
            StreamingTurn {
                user_prompt: "current".into(),
                assistant_text: String::new(),
                thinking_text: String::new(),
                activity: String::new(),
                started_at_ms: 1_700_000_000_000,
                attachments: Vec::new(),
                baseline_user_count: None,
                ..StreamingTurn::default()
            },
        );
        state
            .workflows
            .set_attach(Some(WorkflowAttachDraft::from_template(&tpl)));
        let busy_input = prepare_attach_start_run(&state, "", &[]).expect("prepare busy attach");
        let (busy_run_id, _templates, runs) =
            execute_start_run_blocking(&engine, busy_input, 1_700_000_002_000)
                .expect("start_run on busy session");
        let busy_run = runs
            .iter()
            .find(|r| r.id == busy_run_id)
            .expect("busy run present");
        assert!(busy_run.waiting_current_turn);
        assert_eq!(busy_run.current_step_index, -1);
    }

    #[test]
    fn spotlight_kind_tag_matches_go_english_labels() {
        use agent_desk_core::workflow::WorkflowRunStatus;

        assert_eq!(
            spotlight_kind_tag(
                &SpotlightItemKind::Session {
                    session_id: "s1".into(),
                    is_pinned: false,
                    status: SessionStatus::Idle,
                    lifecycle_state: None,
                    label_ids: Vec::new(),
                },
                false,
            ),
            "Session"
        );
        assert_eq!(
            spotlight_kind_tag(
                &SpotlightItemKind::Session {
                    session_id: "s2".into(),
                    is_pinned: false,
                    status: SessionStatus::Idle,
                    lifecycle_state: None,
                    label_ids: Vec::new(),
                },
                true,
            ),
            "Sub"
        );
        assert_eq!(
            spotlight_kind_tag(
                &SpotlightItemKind::Project {
                    project_name: "Alpha".into(),
                    session_count: 2,
                },
                false,
            ),
            "Project"
        );
        assert_eq!(
            spotlight_kind_tag(
                &SpotlightItemKind::WorkflowTemplate {
                    template_id: "wft-1".into(),
                },
                false,
            ),
            "Workflow"
        );
        assert_eq!(
            spotlight_kind_tag(
                &SpotlightItemKind::WorkflowRun {
                    run_id: "wfr-1".into(),
                    status: WorkflowRunStatus::Running,
                    template_name: "Review".into(),
                },
                false,
            ),
            "Workflow"
        );
        assert_eq!(
            spotlight_kind_tag(
                &SpotlightItemKind::AutomationJob {
                    job_id: "job-1".into(),
                    enabled: true,
                },
                false,
            ),
            "Schedule"
        );
    }

    #[test]
    fn spotlight_modal_geometry_clamps_for_desktop_and_compact_viewports() {
        let wide = spotlight_modal_geometry(1440.0, 900.0);
        assert_eq!(wide.width, 780.0);
        assert_eq!(wide.max_height, 620.0);
        assert!((wide.top_offset - 108.0).abs() < 0.01);
        assert!(wide.detail_width >= 320.0 && wide.detail_width <= 340.0);

        let compact = spotlight_modal_geometry(700.0, 520.0);
        assert_eq!(compact.width, 668.0);
        assert!(compact.top_offset + compact.max_height + 24.0 <= 520.0 + 0.01);
        assert!(compact.max_height >= 300.0);
        assert!(compact.detail_width >= 240.0 && compact.detail_width < compact.width * 0.5);
    }

    fn test_upload_attachment(id: &str) -> PromptAttachment {
        PromptAttachment {
            id: id.to_string(),
            kind: ATTACHMENT_KIND_UPLOAD.to_string(),
            name: format!("{id}.png"),
            mime_type: "image/png".to_string(),
            size_bytes: 128,
            is_image: true,
            ..Default::default()
        }
    }

    #[test]
    fn queue_cleanup_deletes_only_unreferenced_draft_uploads() {
        let mut attachments = AttachmentUiState::default();
        attachments
            .add_ready_item(
                "session:s1",
                ComposerAttachmentItem::ready_upload(0, test_upload_attachment("att-draft"), None),
            )
            .expect("add draft chip");

        // Remaining queue for s1 only references att-shared (the removed
        // prompt's att-q1/att-gone are no longer queued anywhere).
        let mut queues: HashMap<String, VecDeque<QueuedPrompt>> = HashMap::new();
        queues.insert(
            "s1".to_string(),
            VecDeque::from([QueuedPrompt {
                id: 2,
                prompt: "keep".to_string(),
                model: None,
                agent_type: None,
                attachments: vec![test_upload_attachment("att-shared")],
            }]),
        );

        let removed = vec![
            test_upload_attachment("att-q1"),
            test_upload_attachment("att-gone"),
            test_upload_attachment("att-draft"), // still on composer chip -> keep
            test_upload_attachment("att-shared"), // still queued -> keep
            PromptAttachment {
                kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
                rel_path: "src/lib.rs".to_string(),
                ..Default::default()
            }, // workspace refs are never deleted
        ];

        let ids = unreferenced_draft_upload_ids(&attachments, &queues, &removed);
        assert_eq!(ids, vec!["att-gone".to_string(), "att-q1".to_string()]);
    }

    #[test]
    fn dispatch_queued_error_classifies_permanent_attachment_failures() {
        fn err() -> AttachmentError {
            AttachmentError::Invalid {
                code: "invalid_attachment",
                message: "bad".to_string(),
            }
        }
        assert!(is_permanent_attachment_error(&AttachmentError::NotFound {
            code: "attachment_not_found",
            message: String::new(),
        }));
        assert!(is_permanent_attachment_error(&AttachmentError::Forbidden {
            code: "attachment_forbidden",
            message: String::new(),
        }));
        assert!(is_permanent_attachment_error(&err()));
        assert!(is_permanent_attachment_error(&AttachmentError::TooLarge {
            code: "attachment_too_large",
            message: String::new(),
        }));
        assert!(is_permanent_attachment_error(&AttachmentError::Conflict {
            code: "attachment_bound",
            message: String::new(),
        }));
        assert!(!is_permanent_attachment_error(&AttachmentError::Storage(
            agent_desk_core::models::CoreError::Parse("io".to_string())
        )));
    }

    #[test]
    fn resolve_local_image_path_checks_state_then_hub_fallback_and_workspace_containment() {
        struct TempDir(std::path::PathBuf);
        impl TempDir {
            fn new(tag: &str) -> Self {
                let dir = std::env::temp_dir().join(format!(
                    "agent-desk-view-att-{tag}-{}-{}",
                    std::process::id(),
                    now_epoch_ms()
                ));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                Self(dir)
            }
            fn path(&self) -> &Path {
                &self.0
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\nrest-of-payload";

        // --- state.db leg: upload record resolves to its managed file path ---
        let dir = TempDir::new("state");
        let store = SettingsStore::open(dir.path().join("state.db")).unwrap();
        let hub_db = dir.path().join("hub.db"); // absent -> no fallback records
        let rec = save_uploaded_attachment(&store, "shot.png", PNG_MAGIC, 1_700_000_000_000)
            .expect("save upload");
        let att = rec.attachment.clone();
        assert!(att.is_image && att.kind == ATTACHMENT_KIND_UPLOAD);

        let resolved =
            resolve_local_image_path(Some(&store), Some(&hub_db), None, &att, None, None)
                .expect("state.db upload resolves");
        assert_eq!(resolved, std::fs::canonicalize(&rec.disk_path).unwrap());

        // Non-image attachments never resolve to a thumbnail path.
        let text_att = PromptAttachment {
            id: att.id.clone(),
            is_image: false,
            ..att.clone()
        };
        assert!(
            resolve_local_image_path(Some(&store), Some(&hub_db), None, &text_att, None, None)
                .is_none()
        );

        // Unknown id -> None (no record in state.db or hub.db).
        let missing = PromptAttachment {
            id: "att-missing".to_string(),
            is_image: true,
            ..att.clone()
        };
        assert!(
            resolve_local_image_path(Some(&store), Some(&hub_db), None, &missing, None, None)
                .is_none()
        );

        // --- hub.db fallback leg: record only present in legacy hub.db ---
        let hub_dir = TempDir::new("hub");
        let hub_db_path = hub_dir.path().join("hub.db");
        let hub_att_dir = hub_dir.path().join("attachments").join("att-hub1");
        std::fs::create_dir_all(&hub_att_dir).unwrap();
        let hub_disk = hub_att_dir.join("legacy.png");
        std::fs::write(&hub_disk, PNG_MAGIC).unwrap();
        // Minimal AttachmentRecord JSON (camelCase, defaults fill the rest).
        let payload = format!(
            "{{\"attachment\":{{\"id\":\"att-hub1\",\"kind\":\"upload\",\"name\":\"legacy.png\",\"mimeType\":\"image/png\",\"sizeBytes\":{},\"isImage\":true}},\"diskPath\":\"{}\",\"status\":\"draft\"}}",
            PNG_MAGIC.len(),
            hub_disk.display()
        );
        let sql = format!(
            "CREATE TABLE kv_records (bucket TEXT NOT NULL, id TEXT NOT NULL, payload TEXT NOT NULL, updated_at TEXT NOT NULL, PRIMARY KEY (bucket, id));\
             INSERT INTO kv_records (bucket, id, payload, updated_at) VALUES ('attachment', 'att-hub1', '{}', '2026-12-01T10:00:00Z');",
            payload.replace('\'', "''")
        );
        let mut child = std::process::Command::new("sqlite3")
            .arg(&hub_db_path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("sqlite3 should spawn");
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(sql.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "sqlite3 failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        // No state.db record -> hub.db fallback resolves the legacy upload.
        let hub_att = PromptAttachment {
            id: "att-hub1".to_string(),
            kind: ATTACHMENT_KIND_UPLOAD.to_string(),
            name: "legacy.png".to_string(),
            rel_path: String::new(),
            mime_type: "image/png".to_string(),
            size_bytes: PNG_MAGIC.len() as i64,
            is_image: true,
        };
        let hub_resolved =
            resolve_local_image_path(None, Some(&hub_db_path), None, &hub_att, None, None)
                .expect("hub.db fallback resolves");
        assert_eq!(hub_resolved, std::fs::canonicalize(&hub_disk).unwrap());

        // --- workspace leg: containment inside the workspace root ---
        let ws_dir = TempDir::new("ws");
        let ws_root = ws_dir.path().join("project");
        std::fs::create_dir_all(ws_root.join("assets")).unwrap();
        let ws_img = ws_root.join("assets").join("pic.png");
        std::fs::write(&ws_img, PNG_MAGIC).unwrap();
        let ws_path = ws_root.to_string_lossy().to_string();
        let ws_att = PromptAttachment {
            kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
            rel_path: "assets/pic.png".to_string(),
            name: "pic.png".to_string(),
            mime_type: "image/png".to_string(),
            size_bytes: PNG_MAGIC.len() as i64,
            is_image: true,
            ..Default::default()
        };
        let ws_resolved = resolve_local_image_path(
            None,
            Some(&hub_db),
            Some(&ws_path),
            &ws_att,
            None,
            Some(dir.path()),
        )
        .expect("workspace image resolves");
        assert_eq!(ws_resolved, std::fs::canonicalize(&ws_img).unwrap());

        // Traversal outside the workspace root is rejected.
        let escape_att = PromptAttachment {
            rel_path: "../outside.png".to_string(),
            ..ws_att.clone()
        };
        assert!(
            resolve_local_image_path(
                None,
                Some(&hub_db),
                Some(&ws_path),
                &escape_att,
                None,
                Some(dir.path()),
            )
            .is_none()
        );

        // A symlink escaping the workspace root is rejected too.
        #[cfg(unix)]
        {
            let outside = dir.path().join("outside.png");
            std::fs::write(&outside, PNG_MAGIC).unwrap();
            let link = ws_root.join("link.png");
            let _ = std::os::unix::fs::symlink(&outside, &link);
            let link_att = PromptAttachment {
                rel_path: "link.png".to_string(),
                ..ws_att.clone()
            };
            assert!(
                resolve_local_image_path(
                    None,
                    Some(&hub_db),
                    Some(&ws_path),
                    &link_att,
                    None,
                    Some(dir.path()),
                )
                .is_none()
            );
        }
    }

    #[test]
    fn agent_model_locked_unlocks_all_six_supported_agents_only() {
        assert!(!agent_model_locked(&AgentType::Antigravity));
        assert!(!agent_model_locked(&AgentType::Cline));
        assert!(!agent_model_locked(&AgentType::Cursor));
        assert!(!agent_model_locked(&AgentType::Devin));
        assert!(!agent_model_locked(&AgentType::OpenCode));
        assert!(!agent_model_locked(&AgentType::Codex));
        assert!(agent_model_locked(&AgentType::Other("future-agent".into())));
    }

    #[test]
    fn coalesce_acp_events_merges_adjacent_stream_chunks_and_preserves_order() {
        use agent_desk_core::acp::AcpUpdateKind;

        let events = vec![
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Xin ".into(),
                tool: None,
            },
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "chào".into(),
                tool: None,
            },
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "step 1".into(),
                tool: None,
            },
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "step 2".into(),
                tool: None,
            },
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "xong".into(),
                tool: None,
            },
            AcpEvent::TurnCompleted {
                session_id: "s1".into(),
                cancelled: false,
                error: None,
            },
        ];

        let merged = coalesce_acp_events(events);
        assert_eq!(merged.len(), 5);
        assert_eq!(
            merged[0],
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Xin chào".into(),
                tool: None,
            }
        );
        assert_eq!(
            merged[1],
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "step 1".into(),
                tool: None,
            }
        );
        assert_eq!(
            merged[2],
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "step 2".into(),
                tool: None,
            }
        );
        assert_eq!(
            merged[3],
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "xong".into(),
                tool: None,
            }
        );
        assert!(matches!(merged[4], AcpEvent::TurnCompleted { .. }));
    }

    #[test]
    fn coalesce_acp_events_preserves_distinct_tools_and_merges_same_id_output_deltas() {
        use agent_desk_core::acp::{AcpToolStatus, AcpToolUpdate, AcpUpdateKind};

        let events = vec![
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "cmd 1".into(),
                tool: Some(AcpToolUpdate {
                    tool_call_id: "t1".into(),
                    tool_name: "run_command".into(),
                    title: "run_command: cmd 1".into(),
                    status: AcpToolStatus::Running,
                    ..AcpToolUpdate::default()
                }),
            },
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "a".into(),
                tool: Some(AcpToolUpdate {
                    tool_call_id: "t1".into(),
                    tool_name: "run_command".into(),
                    title: String::new(),
                    status: AcpToolStatus::Running,
                    output: "a\n".into(),
                    output_append: true,
                    ..AcpToolUpdate::default()
                }),
            },
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "b".into(),
                tool: Some(AcpToolUpdate {
                    tool_call_id: "t1".into(),
                    tool_name: "run_command".into(),
                    title: String::new(),
                    status: AcpToolStatus::Running,
                    output: "b\n".into(),
                    output_append: true,
                    ..AcpToolUpdate::default()
                }),
            },
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: String::new(),
                tool: Some(AcpToolUpdate {
                    tool_call_id: "t1".into(),
                    status: AcpToolStatus::Completed,
                    ..AcpToolUpdate::default()
                }),
            },
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "cmd 2".into(),
                tool: Some(AcpToolUpdate {
                    tool_call_id: "t2".into(),
                    tool_name: "run_command".into(),
                    title: "run_command: cmd 2".into(),
                    status: AcpToolStatus::Running,
                    ..AcpToolUpdate::default()
                }),
            },
        ];

        let merged = coalesce_acp_events(events);
        assert_eq!(merged.len(), 4);
        match &merged[1] {
            AcpEvent::Update {
                text,
                tool: Some(t),
                ..
            } => {
                assert_eq!(text, "b");
                assert_eq!(t.tool_call_id, "t1");
                assert_eq!(t.output, "a\nb\n");
                assert!(t.output_append);
            }
            other => panic!("expected merged output delta, got {other:?}"),
        }
        assert!(matches!(
            &merged[2],
            AcpEvent::Update { tool: Some(t), .. } if t.tool_call_id == "t1" && t.status == AcpToolStatus::Completed
        ));
        assert!(matches!(
            &merged[3],
            AcpEvent::Update { tool: Some(t), .. } if t.tool_call_id == "t2"
        ));

        // Anonymous ToolActivity updates with DIFFERENT text must not collapse into one.
        let anon_merged = coalesce_acp_events(vec![
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "Read a.rs".into(),
                tool: None,
            },
            AcpEvent::Update {
                session_id: "s1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "Read b.rs".into(),
                tool: None,
            },
        ]);
        assert_eq!(anon_merged.len(), 2);
    }

    #[test]
    fn compute_chat_list_splice_returns_minimal_suffix_range_and_skips_unchanged() {
        let m0 = ChatMessage {
            id: "m0".into(),
            role: "user".into(),
            content: "hi".into(),
            ..ChatMessage::default()
        };
        let m1 = ChatMessage {
            id: "m1".into(),
            role: "assistant".into(),
            content: "hello".into(),
            ..ChatMessage::default()
        };
        let m2 = ChatMessage {
            id: "m2".into(),
            role: "user".into(),
            content: "next".into(),
            ..ChatMessage::default()
        };

        let prev_rows = vec![
            ChatRow::Message { message_index: 0 },
            ChatRow::Message { message_index: 1 },
            ChatRow::StreamingTurn,
        ];
        let prev_msgs = vec![m0.clone(), m1.clone()];

        let empty_set: HashSet<String> = HashSet::new();
        let prev_snap = ChatRowDiffSnap {
            msgs: &prev_msgs,
            subagents: &[],
            stopping_ids: &empty_set,
            split_sub_ids: &empty_set,
        };
        // Unchanged rows & messages -> None (no splice, no reset).
        assert_eq!(
            compute_chat_list_splice(&prev_rows, &prev_snap, &prev_rows, &prev_snap),
            None
        );

        // Appending a new persisted user message before StreamingTurn splices only the suffix [2..3] -> 2 rows.
        let next_rows = vec![
            ChatRow::Message { message_index: 0 },
            ChatRow::Message { message_index: 1 },
            ChatRow::Message { message_index: 2 },
            ChatRow::StreamingTurn,
        ];
        let next_msgs = vec![m0, m1, m2];
        let next_snap = ChatRowDiffSnap {
            msgs: &next_msgs,
            subagents: &[],
            stopping_ids: &empty_set,
            split_sub_ids: &empty_set,
        };
        assert_eq!(
            compute_chat_list_splice(&prev_rows, &prev_snap, &next_rows, &next_snap),
            Some((2..3, 2))
        );
    }

    #[test]
    fn clamp_modal_dimension_caps_pixel_limits_and_preserves_relative_bounds() {
        assert_eq!(
            clamp_modal_dimension(Some(px(720.0).into()), 600.0),
            px(600.0).into()
        );
        assert_eq!(
            clamp_modal_dimension(Some(px(520.0).into()), 600.0),
            px(520.0).into()
        );
        assert_eq!(clamp_modal_dimension(None, 600.0), px(600.0).into());
        assert_eq!(
            clamp_modal_dimension(Some(gpui::relative(0.9).into()), 600.0),
            gpui::relative(0.9).into()
        );
    }

    #[test]
    fn compute_chat_list_splice_detects_live_subagent_and_stopping_changes() {
        use crate::state::InlineSubagentEntry;

        let m0 = ChatMessage {
            id: "m0".into(),
            role: "user".into(),
            content: "hi".into(),
            ..ChatMessage::default()
        };
        let m1 = ChatMessage {
            id: "m1".into(),
            role: "assistant".into(),
            content: "spawning".into(),
            ..ChatMessage::default()
        };
        let msgs = vec![m0, m1];

        let sub_inline = SubagentInfo {
            id: "sub-a".into(),
            parent_id: "p1".into(),
            name: "Alpha".into(),
            status: SessionStatus::Running,
            activity: "Reading files".into(),
            ..SubagentInfo::default()
        };
        let sub_fallback = SubagentInfo {
            id: "sub-fb".into(),
            parent_id: "p1".into(),
            name: "Fallback".into(),
            status: SessionStatus::Running,
            activity: "Waiting".into(),
            ..SubagentInfo::default()
        };

        let rows = vec![
            ChatRow::Message { message_index: 0 },
            ChatRow::Message { message_index: 1 },
            ChatRow::SubagentGroup {
                entries: vec![InlineSubagentEntry {
                    id: "sub-a".into(),
                    fallback_name: "Alpha".into(),
                    fallback_role: "research".into(),
                }],
            },
            ChatRow::SubagentsFallback {
                subagent_ids: vec!["sub-fb".into()],
            },
        ];

        let empty_set: HashSet<String> = HashSet::new();
        let prev_subs = vec![sub_inline.clone(), sub_fallback.clone()];
        let prev_snap = ChatRowDiffSnap {
            msgs: &msgs,
            subagents: &prev_subs,
            stopping_ids: &empty_set,
            split_sub_ids: &empty_set,
        };

        // Nothing changed -> None.
        assert_eq!(
            compute_chat_list_splice(&rows, &prev_snap, &rows, &prev_snap),
            None
        );

        // Activity change on inline subagent at index 2 -> splices 2..4 (not 0..1).
        let mut next_activity_subs = prev_subs.clone();
        next_activity_subs[0].activity = "Running tests".into();
        let next_activity_snap = ChatRowDiffSnap {
            msgs: &msgs,
            subagents: &next_activity_subs,
            stopping_ids: &empty_set,
            split_sub_ids: &empty_set,
        };
        assert_eq!(
            compute_chat_list_splice(&rows, &prev_snap, &rows, &next_activity_snap),
            Some((2..4, 2))
        );

        // Status change on inline subagent at index 2 -> splices 2..4.
        let mut next_status_subs = prev_subs.clone();
        next_status_subs[0].status = SessionStatus::Idle;
        let next_status_snap = ChatRowDiffSnap {
            msgs: &msgs,
            subagents: &next_status_subs,
            stopping_ids: &empty_set,
            split_sub_ids: &empty_set,
        };
        assert_eq!(
            compute_chat_list_splice(&rows, &prev_snap, &rows, &next_status_snap),
            Some((2..4, 2))
        );

        // Stopping state change on inline subagent at index 2 -> splices 2..4.
        let mut stopping = HashSet::new();
        stopping.insert("sub-a".to_string());
        let next_stopping_snap = ChatRowDiffSnap {
            msgs: &msgs,
            subagents: &prev_subs,
            stopping_ids: &stopping,
            split_sub_ids: &empty_set,
        };
        assert_eq!(
            compute_chat_list_splice(&rows, &prev_snap, &rows, &next_stopping_snap),
            Some((2..4, 2))
        );

        // Split pane open-state change on inline subagent at index 2 -> splices 2..4.
        let mut split_open = HashSet::new();
        split_open.insert("sub-a".to_string());
        let next_split_snap = ChatRowDiffSnap {
            msgs: &msgs,
            subagents: &prev_subs,
            stopping_ids: &empty_set,
            split_sub_ids: &split_open,
        };
        assert_eq!(
            compute_chat_list_splice(&rows, &prev_snap, &rows, &next_split_snap),
            Some((2..4, 2))
        );

        // Fallback-only activity change at index 3 -> splices 3..4 only.
        let mut next_fb_subs = prev_subs.clone();
        next_fb_subs[1].activity = "Done".into();
        let next_fb_snap = ChatRowDiffSnap {
            msgs: &msgs,
            subagents: &next_fb_subs,
            stopping_ids: &empty_set,
            split_sub_ids: &empty_set,
        };
        assert_eq!(
            compute_chat_list_splice(&rows, &prev_snap, &rows, &next_fb_snap),
            Some((3..4, 1))
        );
    }

    #[test]
    fn resolve_composer_action_layout_matches_go_semantics() {
        // Idle without draft: send enabled but dimmed, no stop button.
        assert_eq!(
            resolve_composer_action_layout(
                ComposerEligibility::Enabled,
                false,
                false,
                false,
                false,
                false,
            ),
            ComposerActionLayout {
                show_send: true,
                send_enabled: true,
                send_dimmed: true,
                stop_variant: None,
            }
        );

        // Idle with draft: send enabled and solid, no stop button.
        assert_eq!(
            resolve_composer_action_layout(
                ComposerEligibility::Enabled,
                false,
                false,
                true,
                false,
                false,
            ),
            ComposerActionLayout {
                show_send: true,
                send_enabled: true,
                send_dimmed: false,
                stop_variant: None,
            }
        );

        // Running without draft: primary spinning stop button replaces send.
        assert_eq!(
            resolve_composer_action_layout(
                ComposerEligibility::QueueWhileBusy,
                true,
                false,
                false,
                false,
                false,
            ),
            ComposerActionLayout {
                show_send: false,
                send_enabled: true,
                send_dimmed: false,
                stop_variant: Some(ComposerStopButtonVariant::Primary),
            }
        );

        // Running with draft: circular send/queue + secondary spinning stop button.
        assert_eq!(
            resolve_composer_action_layout(
                ComposerEligibility::QueueWhileBusy,
                true,
                false,
                true,
                false,
                false,
            ),
            ComposerActionLayout {
                show_send: true,
                send_enabled: true,
                send_dimmed: false,
                stop_variant: Some(ComposerStopButtonVariant::Secondary),
            }
        );

        // Waiting permission while running: amber Warn stop button (no ring).
        assert_eq!(
            resolve_composer_action_layout(
                ComposerEligibility::QueueWhileBusy,
                true,
                true,
                false,
                false,
                false,
            ),
            ComposerActionLayout {
                show_send: false,
                send_enabled: true,
                send_dimmed: false,
                stop_variant: Some(ComposerStopButtonVariant::Warn),
            }
        );

        // Workflow-locked with active local turn: primary stop button, no send.
        assert_eq!(
            resolve_composer_action_layout(
                ComposerEligibility::DisabledWorkflowLocked,
                true,
                false,
                true,
                false,
                false,
            ),
            ComposerActionLayout {
                show_send: false,
                send_enabled: true,
                send_dimmed: false,
                stop_variant: Some(ComposerStopButtonVariant::Primary),
            }
        );

        // Disabled session without active turn: disabled send button, no stop button.
        assert_eq!(
            resolve_composer_action_layout(
                ComposerEligibility::DisabledNoWorkspacePath,
                false,
                false,
                true,
                false,
                false,
            ),
            ComposerActionLayout {
                show_send: true,
                send_enabled: false,
                send_dimmed: false,
                stop_variant: None,
            }
        );
    }

    #[test]
    fn should_show_composer_send_hint_hides_on_narrow_panes() {
        assert!(!should_show_composer_send_hint(false, 800.0));
        assert!(should_show_composer_send_hint(true, 800.0));
        assert!(should_show_composer_send_hint(true, 560.0));
        assert!(!should_show_composer_send_hint(true, 559.0));
        assert!(!should_show_composer_send_hint(true, 360.0));
        assert!(should_show_composer_send_hint(true, 0.0));
        assert!(should_show_composer_send_hint(true, f32::NAN));
    }

    #[test]
    fn clamp_composer_popover_width_clamps_for_narrow_panes_and_preserves_floor() {
        assert_eq!(clamp_composer_popover_width(320.0, 34.0, 800.0), 320.0);
        assert_eq!(clamp_composer_popover_width(380.0, 0.0, 400.0), 320.0);
        assert_eq!(clamp_composer_popover_width(320.0, 34.0, 360.0), 246.0);
        assert_eq!(clamp_composer_popover_width(360.0, 0.0, 240.0), 200.0);
        assert_eq!(clamp_composer_popover_width(320.0, 34.0, 0.0), 320.0);
    }

    #[test]
    fn should_render_composer_popovers_hides_behind_modals_and_root_overlays() {
        assert!(should_render_composer_popovers(
            false, false, false, false, false,
        ));
        assert!(!should_render_composer_popovers(
            true, false, false, false, false,
        ));
        assert!(!should_render_composer_popovers(
            false, true, false, false, false,
        ));
        assert!(!should_render_composer_popovers(
            false, false, true, false, false,
        ));
        assert!(!should_render_composer_popovers(
            false, false, false, true, false,
        ));
        assert!(!should_render_composer_popovers(
            false, false, false, false, true,
        ));
    }

    #[test]
    fn chat_stream_lists_share_bottom_alignment_across_draft_and_session() {
        let session_list = new_chat_stream_list(0);
        let draft_list = new_chat_stream_list(1);
        assert_eq!(session_list.item_count(), 0);
        assert_eq!(draft_list.item_count(), 1);
        // Bottom-aligned GPUI lists anchor their initial logical scroll offset
        // at the end (`item_ix == item_count`), whereas top-aligned lists start at 0.
        assert_eq!(draft_list.logical_scroll_top().item_ix, 1);
        let top_list = ListState::new(1, ListAlignment::Top, px(320.0));
        assert_eq!(top_list.logical_scroll_top().item_ix, 0);
    }
}
