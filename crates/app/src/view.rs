use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::manager::{
    SessionCreateFailedCallback, SessionCreatedCallback, StartSessionOptions,
};
use agent_desk_core::acp::{AcpEvent, AgentRuntime, PendingPermissionInfo, build_acp_prompt_text};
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
use agent_desk_core::gitdiff::{
    DiffFileStatus, DiffLineType, DiffSource, collect_session_diff_scope,
    compute_workspace_diff_summary, compute_workspace_file_diff,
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
    AgentType, ChatMessage, ProjectCloneStatus, PromptAttachment, Session, SessionBranchOrigin,
    SessionGroup, SessionLabel, SessionLifecycleState, SessionStatus, SubagentInfo,
    WorkspaceSnapshot,
};
#[cfg(test)]
use agent_desk_core::network::AccessUrlKind;
use agent_desk_core::network::{AccessEndpoint, access_url_priority};
use agent_desk_core::questions::{AskQuestionAnswer, split_recommended_option};
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::skills::discover_installed_skills;
use agent_desk_core::tunnel::TunnelState;
use agent_desk_core::voice::engine::{DesktopVoiceRuntime, MacOsSayBackend};
use agent_desk_core::workflow::{
    MAX_FINISHED_WORKFLOW_RUNS_IN_STATE, StartRunInput, WorkflowError, WorkflowRunStatus,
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
    AnyElement, App, ClipboardItem, Context, Div, ElementId, Entity, ExternalPaths, FocusHandle,
    FontWeight, Image, ImageFormat, IntoElement, KeyDownEvent, ListAlignment, ListState,
    MouseButton, ObjectFit, PathPromptOptions, Render, Rgba, ScrollHandle, SharedString, Stateful,
    Subscription, Task, Window, div, img, list, prelude::*, px, rgb, rgba,
};

use crate::attachment_state::{
    AttachmentUiState, ComposerAttachmentItem, ComposerAttachmentStatus, ComposerDraftContext,
    apply_at_mention_selection, extract_active_at_mention_query, format_attachment_size,
    has_workspace_attachment_for, is_base_query_char, is_valid_preceding_boundary,
    merge_queued_attachments,
};

use crate::automation_state::{
    AutomationEditorField, apply_automation_engine_availability,
    automation_session_delete_guard_message,
};
use crate::composer::ComposerView;
use crate::desktop_ux_view::{
    ActiveSplitDrag, composer_allows_empty_submit, render_quote_action_chip,
    resolve_shortcut_dispatch,
};
use crate::project_manager_state::{ProjectDeleteTarget, ProjectManagerState, ProjectManagerTab};
use crate::quote_reply::{
    compose_prompt_with_quote, detect_leading_skill_token, quote_from_chat_message,
    quote_from_tool_output,
};
use crate::shortcuts::{ShortcutsModalTab, load_shortcut_overrides, resolve_effective_bindings};
use crate::split_layout::{SplitWorkspaceLayout, SplitWorkspaceManager};
use crate::state::{
    ActiveHeaderPopover, ActiveModal, ChatRow, ChatViewMode, ComposerEligibility, DiffFilter,
    DiffRow, ImageLightboxState, InboxRow, InlineRenameState, NewSessionDraft, QueuedPrompt,
    SpotlightActionKind, SpotlightItem, SpotlightItemKind, SpotlightRow, StreamingTurn,
    WorkspaceState, chat_load_more_splice, format_relative_time,
};
use crate::voice_state::{DesktopVoiceState, VoiceTarget, resolve_active_voice_target};
use crate::workflow_state::{
    WorkflowAttachCombineMode, WorkflowAttachDraft, WorkflowStepEditorTarget, WorkflowTab,
    can_send_with_attach,
};
use crate::workflow_view::{
    BackgroundWorkflowReloadResolution, active_attach_workspace_filter,
    apply_workflow_engine_availability, collect_workflow_attachable_sessions,
    composer_attach_exclude_session_id, execute_start_run_blocking, format_workflow_error,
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
        ToggleSpotlight
    ]
);

const TOOL_SUMMARY_MAX_CHARS: usize = 80;
const THINKING_PREVIEW_MAX_CHARS: usize = 96;
const BRANCH_PREVIEW_MAX_CHARS: usize = 72;
const SERVER_ERROR_MAX_CHARS: usize = 48;
const PROJECT_AUTO_APPROVE_MAX_CHARS: usize = 20;
const MAX_DISPLAYED_WARNINGS: usize = 3;
const MSG_LOAD_ERR_PREFIX: &str = "Không thể tải tin nhắn:";
const AUTO_APPROVE_ERR_PREFIX: &str = "Auto-Approve lỗi:";
const SUBAGENT_POLL_INTERVAL: Duration = Duration::from_secs(3);
const SUBAGENT_STOPPED_SUMMARY: &str = "Đã dừng bởi người dùng";

/// Formats the Global Auto-Approve pill label for the sidebar footer.
pub fn global_auto_approve_label(enabled: bool) -> &'static str {
    if enabled {
        "Tự duyệt: Bật"
    } else {
        "Tự duyệt: Tắt"
    }
}

/// Formats the Project-scoped Auto-Approve pill label with UTF-8 char-safe truncation.
pub fn project_auto_approve_label(project: &str, enabled: bool) -> String {
    let clean = truncate_chars(project, PROJECT_AUTO_APPROVE_MAX_CHARS);
    let status = if enabled { "Bật" } else { "Tắt" };
    if clean.is_empty() {
        format!("Tự duyệt dự án: {status}")
    } else {
        format!("Tự duyệt {clean}: {status}")
    }
}

/// Formats the Session header Auto-Approve badge distinguishing direct override vs inherited scope.
pub fn session_auto_approve_badge(direct: bool, source: Option<AutoApproveScope>) -> &'static str {
    if direct {
        "Tự duyệt: Bật"
    } else {
        match source {
            Some(AutoApproveScope::Session) => "Tự duyệt: Bật",
            Some(AutoApproveScope::Project) => "Tự duyệt · Dự án",
            Some(AutoApproveScope::Global) => "Tự duyệt · Toàn cục",
            None => "Tự duyệt: Tắt",
        }
    }
}

fn auto_approve_pill_colors(
    pending: bool,
    direct_on: bool,
    inherited_on: bool,
) -> (Rgba, Rgba, Rgba, u32) {
    if pending {
        (rgb(0x3f3f46), rgb(0x27272a), rgb(0xa1a1aa), 0x71717a)
    } else if direct_on {
        (
            rgb_alpha(0x22c55e, 0x66),
            rgb_alpha(0x22c55e, 0x22),
            rgb(0x4ade80),
            0x22c55e,
        )
    } else if inherited_on {
        (
            rgb_alpha(0x22c55e, 0x44),
            rgb_alpha(0x22c55e, 0x16),
            rgb(0x86efac),
            0x4ade80,
        )
    } else {
        (rgb(0x3f3f46), rgb(0x27272a), rgb(0xa1a1aa), 0x52525b)
    }
}

fn auto_approve_pill_base(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    pending: bool,
    direct_on: bool,
    inherited_on: bool,
) -> Stateful<Div> {
    let (aa_border, aa_bg, aa_text, aa_dot) =
        auto_approve_pill_colors(pending, direct_on, inherited_on);
    let mut pill = div()
        .id(id)
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(999.0))
        .border_1()
        .border_color(aa_border)
        .bg(aa_bg)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(aa_text)
        .child(
            div()
                .w(px(6.0))
                .h(px(6.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(rgb(aa_dot)),
        )
        .child(label.into());
    if !pending {
        pill = pill.cursor_pointer().hover(move |style| {
            if direct_on {
                style.bg(rgb_alpha(0x22c55e, 0x33))
            } else if inherited_on {
                style.bg(rgb_alpha(0x22c55e, 0x28))
            } else {
                style.bg(rgb(0x3f3f46))
            }
        });
    }
    pill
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct ServerStatusBadgeModel {
    is_running: bool,
    primary_text: String,
    badge_text: String,
}

fn server_status_badge_model(status: &ServerRuntimeStatus) -> ServerStatusBadgeModel {
    match status {
        ServerRuntimeStatus::Running {
            local_url,
            auth_enabled,
            ..
        } => ServerStatusBadgeModel {
            is_running: true,
            primary_text: local_url.clone(),
            badge_text: if *auth_enabled { "PIN" } else { "Mở" }.to_string(),
        },
        ServerRuntimeStatus::Failed(msg) => {
            let compact = truncate_chars(msg, SERVER_ERROR_MAX_CHARS);
            let primary_text = if compact.is_empty() {
                "Server tắt".to_string()
            } else {
                format!("Server tắt · {compact}")
            };
            ServerStatusBadgeModel {
                is_running: false,
                primary_text,
                badge_text: "Lỗi".to_string(),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ServerFooterModel {
    is_running: bool,
    primary_url: Option<String>,
    primary_label: String,
    primary_text: String,
    badge_text: String,
    keep_awake_enabled: bool,
    keep_awake_label: String,
    has_multiple_urls: bool,
}

fn server_footer_model(
    status: &ServerRuntimeStatus,
    access_urls: &[AccessEndpoint],
    keep_awake_enabled: bool,
) -> ServerFooterModel {
    let badge = server_status_badge_model(status);
    let keep_awake_label = if keep_awake_enabled {
        "Giữ thức: Bật"
    } else {
        "Giữ thức: Tắt"
    }
    .to_string();

    match status {
        ServerRuntimeStatus::Running { local_url, .. } => {
            let preferred = access_urls
                .iter()
                .min_by_key(|endpoint| access_url_priority(endpoint.kind));
            let (primary_url, primary_label, primary_text) = match preferred {
                Some(endpoint) => (
                    Some(endpoint.url.clone()),
                    endpoint.label.clone(),
                    endpoint.url.clone(),
                ),
                None => (
                    Some(local_url.clone()),
                    "Local".to_string(),
                    local_url.clone(),
                ),
            };
            ServerFooterModel {
                is_running: true,
                primary_url,
                primary_label,
                primary_text,
                badge_text: badge.badge_text,
                keep_awake_enabled,
                keep_awake_label,
                has_multiple_urls: access_urls.len() > 1,
            }
        }
        ServerRuntimeStatus::Failed(_) => ServerFooterModel {
            is_running: false,
            primary_url: None,
            primary_label: String::new(),
            primary_text: badge.primary_text,
            badge_text: badge.badge_text,
            keep_awake_enabled,
            keep_awake_label,
            has_multiple_urls: false,
        },
    }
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

/// Returns the Vietnamese status label and accent RGB color for a session status.
pub fn status_badge_meta(status: &SessionStatus) -> (&'static str, u32) {
    match status {
        SessionStatus::Running => ("Đang chạy", 0x22c55e),
        SessionStatus::WaitingPermission => ("Cần duyệt", 0xf59e0b),
        SessionStatus::Idle => ("Sẵn sàng", 0x71717a),
        SessionStatus::Error => ("Lỗi", 0xef4444),
    }
}

/// Returns the Inbox pill label and RGB color, distinguishing `"Chờ subagent"` from direct `"Đang chạy"`.
pub fn inbox_status_badge_meta(
    status: &SessionStatus,
    waiting_subagents: bool,
) -> (&'static str, u32) {
    if *status == SessionStatus::Running && waiting_subagents {
        ("Chờ subagent", 0x06b6d4)
    } else {
        status_badge_meta(status)
    }
}

pub(crate) fn subagent_status_badge_meta(sub: &SubagentInfo) -> (&'static str, u32) {
    if sub.has_pending_permission || sub.status == SessionStatus::WaitingPermission {
        ("Cần duyệt", 0xf59e0b)
    } else if sub.status == SessionStatus::Running {
        ("Đang chạy", 0x22c55e)
    } else if sub.status == SessionStatus::Error {
        ("Lỗi", 0xef4444)
    } else {
        ("Rảnh", 0x71717a)
    }
}

pub(crate) fn is_subagent_active(sub: &SubagentInfo) -> bool {
    sub.has_pending_permission
        || matches!(
            sub.status,
            SessionStatus::Running | SessionStatus::WaitingPermission
        )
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
        format!("Subagent: {} (+{extra})", names.join(", "))
    } else {
        format!("Subagent: {}", names.join(", "))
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

/// Returns the short status badge code and accent RGB color for a Git diff file status.
pub fn diff_status_badge_meta(status: &DiffFileStatus) -> (&'static str, u32) {
    match status {
        DiffFileStatus::Modified => ("M", 0xf59e0b),
        DiffFileStatus::Added => ("A", 0x22c55e),
        DiffFileStatus::Deleted => ("D", 0xef4444),
        DiffFileStatus::Renamed => ("R", 0x3b82f6),
        DiffFileStatus::Untracked => ("?", 0x94a3b8),
    }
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

/// Returns the Vietnamese display label for a session lifecycle state.
pub fn lifecycle_label(state: SessionLifecycleState) -> &'static str {
    match state {
        SessionLifecycleState::Active => "Đang làm",
        SessionLifecycleState::OnHold => "Tạm dừng",
        SessionLifecycleState::Complete => "Hoàn tất",
        SessionLifecycleState::Dropped => "Đã hủy",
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

/// Returns a Vietnamese disabled reason hint for the Composer, or `None` when input is editable.
pub fn composer_disabled_hint(eligibility: &ComposerEligibility) -> Option<&'static str> {
    match eligibility {
        ComposerEligibility::Enabled | ComposerEligibility::QueueWhileBusy => None,
        ComposerEligibility::DisabledNonAntigravity => {
            Some("Chỉ hỗ trợ gửi tin nhắn trực tiếp cho phiên Antigravity.")
        }
        ComposerEligibility::DisabledWorkflowLocked => Some(
            "Workflow đang chạy bước trên phiên này — hãy Tạm dừng workflow trước khi gửi tin nhắn tay.",
        ),
        ComposerEligibility::DisabledNoWorkspacePath => {
            Some("Không có đường dẫn workspace hợp lệ để gửi tin nhắn.")
        }
        ComposerEligibility::DisabledCreatingSession => {
            Some("Đang khởi tạo phiên Antigravity mới...")
        }
    }
}

/// Returns the Vietnamese placeholder text for the Composer input based on its eligibility.
pub fn composer_placeholder_for_eligibility(eligibility: &ComposerEligibility) -> &'static str {
    match eligibility {
        ComposerEligibility::Enabled => {
            "Nhập tin nhắn cho Antigravity... (Enter gửi, Shift+Enter xuống dòng)"
        }
        ComposerEligibility::QueueWhileBusy => {
            "Phiên đang chạy — nhập tin nhắn để xếp hàng chờ gửi tiếp..."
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

/// Returns whether `agent` is an app-managed ACP agent (Cline, Cursor, Devin, OpenCode, Codex).
fn is_app_managed_agent(agent: &AgentType) -> bool {
    matches!(
        agent,
        AgentType::Cline
            | AgentType::Cursor
            | AgentType::Devin
            | AgentType::OpenCode
            | AgentType::Codex
    )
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
    format!("Mặc định {}", agent.display_name())
}

fn composer_placeholder(
    draft_agent: Option<AgentType>,
    eligibility: &ComposerEligibility,
) -> String {
    if let Some(agent) = draft_agent
        && *eligibility == ComposerEligibility::Enabled
    {
        format!(
            "Nhập prompt để tạo phiên {} mới... (Enter gửi, Shift+Enter xuống dòng)",
            agent.display_name()
        )
    } else {
        composer_placeholder_for_eligibility(eligibility).to_string()
    }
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

fn should_reset_chat_after_reload(
    prev_selected_id: Option<&str>,
    current_selected_id: Option<&str>,
    prev_chat_rows: &[ChatRow],
    next_chat_rows: &[ChatRow],
) -> bool {
    prev_selected_id != current_selected_id || prev_chat_rows != next_chat_rows
}

fn should_refresh_diff_after_acp_event(
    chat_view_mode: &ChatViewMode,
    prev_selected_id: Option<&str>,
    current_selected_id: Option<&str>,
    completed_session_id: Option<&str>,
) -> bool {
    if *chat_view_mode != ChatViewMode::Diff {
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
    if *chat_view_mode != ChatViewMode::Diff || is_draft {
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

fn session_subtitle(session: &Session) -> String {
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
        "user" => "Bạn",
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
fn composer_attachment_items(state: &WorkspaceState) -> Vec<ComposerAttachmentItem> {
    let Some(key) = current_attachment_draft_key(state) else {
        return Vec::new();
    };
    state.attachments.items_for_key(&key).to_vec()
}

/// `PromptAttachment`s in `Ready` state, ready for submit/dispatch.
fn ready_prompt_attachments(items: &[ComposerAttachmentItem]) -> Vec<PromptAttachment> {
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
) -> Stateful<Div> {
    let bg = if active { rgb(0x2563eb) } else { rgb(0x27272a) };
    let hover_bg = if active { rgb(0x1d4ed8) } else { rgb(0x3f3f46) };
    let text_color = if active { rgb(0xffffff) } else { rgb(0xe4e4e7) };

    div()
        .id(id)
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(bg)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(text_color)
        .flex_shrink_0()
        .child(label.into())
}

fn sidebar_filter_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    count: usize,
    active: bool,
    dot_color: Option<u32>,
) -> Stateful<Div> {
    let bg = if active {
        rgb_alpha(0x2563eb, 0x33)
    } else {
        rgb(0x18181b)
    };
    let border = if active {
        rgb_alpha(0x3b82f6, 0x80)
    } else {
        rgb(0x18181b)
    };
    let hover_bg = if active {
        rgb_alpha(0x2563eb, 0x44)
    } else {
        rgb(0x27272a)
    };
    let text_color = if active { rgb(0xffffff) } else { rgb(0xd4d4d8) };

    let mut left = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .flex_1()
        .min_w(px(0.0));
    if let Some(color_hex) = dot_color {
        left = left.child(
            div()
                .w(px(8.0))
                .h(px(8.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(rgb(color_hex)),
        );
    }
    left = left.child(div().flex_1().min_w(px(0.0)).truncate().child(label.into()));

    div()
        .id(id)
        .w_full()
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .text_sm()
        .text_color(text_color)
        .child(left)
        .child(
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(if active { rgb(0xbfdbfe) } else { rgb(0x71717a) })
                .child(count.to_string()),
        )
}

fn section_heading(title: &'static str) -> Div {
    div()
        .px(px(8.0))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(0x71717a))
        .child(title)
}

fn chat_empty_state_text(load_error: Option<&str>) -> &'static str {
    if load_error.is_some_and(|err| err.starts_with(MSG_LOAD_ERR_PREFIX)) {
        "Không thể tải lịch sử tin nhắn."
    } else {
        "Phiên này chưa có tin nhắn."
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

fn group_usage_counts(state: &WorkspaceState) -> HashMap<String, usize> {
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

fn branch_preview_snippet(msg: &ChatMessage) -> String {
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
        "(tin nhắn trống)".to_string()
    } else {
        compact
    }
}

fn branch_origin_banner_text(origin: &SessionBranchOrigin) -> String {
    let source_title = if !origin.source_session_title.trim().is_empty() {
        origin.source_session_title.trim()
    } else if !origin.source_session_id.trim().is_empty() {
        origin.source_session_id.trim()
    } else {
        "phiên nguồn"
    };
    format!(
        "Nhánh từ {} (bước #{}, {} tin nhắn)",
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

fn session_has_queued_prompts(state: &WorkspaceState, session_id: &str) -> bool {
    state
        .queued_prompts
        .get(session_id)
        .is_some_and(|queue| !queue.is_empty())
}

fn lifecycle_api_value(state: SessionLifecycleState) -> &'static str {
    match state {
        SessionLifecycleState::Active => "active",
        SessionLifecycleState::OnHold => "on_hold",
        SessionLifecycleState::Complete => "complete",
        SessionLifecycleState::Dropped => "dropped",
    }
}

fn render_label_chip(label: &SessionLabel) -> Div {
    let chip_color = label_color_rgb(&label.color);
    div()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(999.0))
        .border_1()
        .border_color(rgb_alpha(chip_color, 0x50))
        .bg(rgb_alpha(chip_color, 0x20))
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_xs()
        .text_color(rgb(0xe4e4e7))
        .child(
            div()
                .w(px(6.0))
                .h(px(6.0))
                .rounded_full()
                .bg(rgb(chip_color)),
        )
        .child(label.name.clone())
}

fn render_group_pill(name: &str) -> Div {
    div()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(999.0))
        .border_1()
        .border_color(rgb_alpha(0x06b6d4, 0x55))
        .bg(rgb_alpha(0x06b6d4, 0x1c))
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(0x67e8f9))
        .child(
            div()
                .w(px(5.0))
                .h(px(5.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(rgb(0x06b6d4)),
        )
        .child(name.to_string())
}

pub(crate) fn metadata_error_banner(message: &str) -> Div {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(rgb(0x7f1d1d))
        .bg(rgb(0x2a1215))
        .text_xs()
        .text_color(rgb(0xfca5a5))
        .child(message.to_string())
}

fn spotlight_kind_badge(kind: &SpotlightItemKind) -> (&'static str, u32) {
    match kind {
        SpotlightItemKind::Session { .. } => ("Phiên", 0x3b82f6),
        SpotlightItemKind::Project { .. } => ("Dự án", 0x22c55e),
        SpotlightItemKind::Group { .. } => ("Nhóm", 0x06b6d4),
        SpotlightItemKind::Label { .. } => ("Nhãn", 0xa855f7),
        SpotlightItemKind::Action { .. } => ("Lệnh", 0xf59e0b),
        SpotlightItemKind::WorkflowTemplate { .. } | SpotlightItemKind::WorkflowRun { .. } => {
            ("Workflow", 0x0ea5e9)
        }
        SpotlightItemKind::AutomationJob { .. } => ("Lịch", 0x14b8a6),
    }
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
    auto_approve_pending: bool,
    show_access_urls: bool,
    pub(crate) copied_url: Option<String>,
    pub(crate) composer: Entity<ComposerView>,
    pub(crate) wizard_input: Entity<ComposerView>,
    pub(crate) spotlight_input: Entity<ComposerView>,
    pub(crate) rename_input: Entity<ComposerView>,
    pub(crate) label_name_input: Entity<ComposerView>,
    pub(crate) group_name_input: Entity<ComposerView>,
    pub(crate) quote_edit_input: Entity<ComposerView>,
    pub(crate) wf_checkpoint_note_input: Entity<ComposerView>,
    pub(crate) wf_tpl_name_input: Entity<ComposerView>,
    pub(crate) wf_tpl_desc_input: Entity<ComposerView>,
    pub(crate) wf_run_name_input: Entity<ComposerView>,
    pub(crate) wf_run_session_title_input: Entity<ComposerView>,
    pub(crate) wf_run_input_title_input: Entity<ComposerView>,
    pub(crate) wf_run_input_desc_input: Entity<ComposerView>,
    pub(crate) wf_step_title_input: Entity<ComposerView>,
    pub(crate) wf_step_prompt_input: Entity<ComposerView>,
    pub(crate) wf_run_editor_workspace_input: Entity<ComposerView>,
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
    pub(crate) ra_pin_input: Entity<ComposerView>,
    pub(crate) ra_name_input: Entity<ComposerView>,
    pub(crate) ra_port_input: Entity<ComposerView>,
    pub(crate) ra_roots_input: Entity<ComposerView>,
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
    pub(crate) ext_search_input: Entity<ComposerView>,
    pub(crate) ext_name_input: Entity<ComposerView>,
    pub(crate) ext_title_input: Entity<ComposerView>,
    pub(crate) ext_desc_input: Entity<ComposerView>,
    pub(crate) ext_body_input: Entity<ComposerView>,
    pub(crate) ext_skills_input: Entity<ComposerView>,
    pub(crate) ext_kv_key_input: Entity<ComposerView>,
    pub(crate) ext_kv_val_input: Entity<ComposerView>,
    active_wizard_perm_id: Option<String>,
    synced_wizard_target: Option<(String, usize)>,
    pub(crate) synced_wf_checkpoint_key: Option<(String, isize)>,
    expanded_perm_args: HashSet<String>,
    deciding_ls_perm_ids: HashSet<String>,
    _wizard_observe_subscription: Subscription,
    _spotlight_observe_subscription: Subscription,
    _wf_observe_subscriptions: Vec<Subscription>,
    _acp_pump_task: Task<()>,
    _server_ui_pump_task: Option<Task<()>>,
    _voice_event_pump_task: Task<()>,
    pub(crate) voice_runtime: DesktopVoiceRuntime,
    pub(crate) voice_req_seq: u64,
    pub(crate) last_voice_target: Option<VoiceTarget>,
    pub(crate) voice_settings_modal_scroll: ScrollHandle,
    pub(crate) focus_handle: FocusHandle,
    modal_previous_focus: Option<FocusHandle>,
    sidebar_scroll: ScrollHandle,
    spotlight_scroll: ScrollHandle,
    label_manager_scroll: ScrollHandle,
    group_manager_scroll: ScrollHandle,
    group_members_scroll: ScrollHandle,
    attach_parent_scroll: ScrollHandle,
    move_project_scroll: ScrollHandle,
    labels_popover_scroll: ScrollHandle,
    group_popover_scroll: ScrollHandle,
    pub(crate) wf_runs_scroll: ScrollHandle,
    pub(crate) wf_run_detail_scroll: ScrollHandle,
    pub(crate) wf_templates_scroll: ScrollHandle,
    pub(crate) wf_modal_scroll: ScrollHandle,
    pub(crate) aut_schedules_scroll: ScrollHandle,
    pub(crate) remote_access_scroll: ScrollHandle,
    pub(crate) project_manager_scroll: ScrollHandle,
    pub(crate) shortcuts_modal_scroll: ScrollHandle,
    pub(crate) secondary_pane_scrolls: HashMap<String, ScrollHandle>,
    pub(crate) active_split_drag: Option<ActiveSplitDrag>,
    inbox_list: ListState,
    chat_list: ListState,
    diff_list: ListState,
    inbox_rows: Vec<InboxRow>,
    chat_rows: Vec<ChatRow>,
    diff_rows: Vec<DiffRow>,
    labels_by_id: HashMap<String, SessionLabel>,
    groups_by_id: HashMap<String, SessionGroup>,
    skills_generation: u64,
    subagent_load_generation: u64,
    subagent_load_in_flight: bool,
    pub(crate) subagent_info_cache: HashMap<String, SubagentInfo>,
    subagent_error_is_stop_warning: bool,
    subagent_error_from_stop: bool,
    expanded_idle_subagents_sessions: HashSet<String>,
    expanded_finished_subagents_sessions: HashSet<String>,
    reload_in_flight: bool,
    reload_queued: bool,
    reload_clear_errors_pending: bool,
    _subagent_poll_task: Option<Task<()>>,
    wf_prompt_guard_in_flight: HashSet<String>,
    wf_queue_guard_in_flight: HashSet<String>,
    pub(crate) wf_attach_submit_in_flight: bool,
    pub(crate) workflow_refresh_generation: u64,
    pub(crate) automation_refresh_generation: u64,
    /// TTL cache shared with the embedded server for `@` mention file listing.
    pub(crate) workspace_file_cache: Arc<WorkspaceFileCache>,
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
        state.apply_models_catalog(acp.models_catalog());
        if let Some(store) = settings_store.as_deref() {
            state.shortcut_overrides = load_shortcut_overrides(store);
            state.split_workspace = SplitWorkspaceManager::load_from_store(store);
        }
        state.sync_split_layout_with_selection(init_now_ms);
        apply_workflow_engine_availability(&mut state.workflows, server_handle.is_some());
        apply_automation_engine_availability(&mut state.automations, server_handle.is_some());

        let view_weak = cx.entity().downgrade();
        let composer = cx.new(|cx| {
            let submit_weak = view_weak.clone();
            let mut input = ComposerView::new(
                composer_placeholder(None, &ComposerEligibility::Enabled),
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
                    this.handle_at_mention_confirm(window, cx);
                });
            });
            let navigate_weak = view_weak.clone();
            input.set_on_navigate(move |delta, _window, cx| {
                let _ = navigate_weak.update(cx, |this, cx| {
                    this.handle_at_mention_navigate(delta, cx);
                });
            });
            let esc_weak = view_weak.clone();
            input.set_on_escape(move |window, cx| {
                let _ = esc_weak.update(cx, |this, cx| {
                    this.handle_composer_escape(window, cx);
                });
            });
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
        let spotlight_input = cx.new(|cx| {
            let mut input = ComposerView::new(
                "Tìm phiên, dự án, nhãn hoặc lệnh... (↑/↓ chọn, Enter mở)",
                move |_query, window, cx| {
                    let _ = spotlight_submit_weak.update(cx, |this, cx| {
                        this.handle_spotlight_submit(window, cx);
                    });
                },
                cx,
            );
            input.set_single_line(true);
            input.set_allow_empty_submit(true);
            input.set_clear_on_submit(false);
            input.set_on_escape(move |window, cx| {
                let _ = spotlight_esc_weak.update(cx, |this, cx| {
                    this.close_active_modal(window, cx);
                });
            });
            input.set_on_navigate(move |delta, _window, cx| {
                let _ = spotlight_nav_weak.update(cx, |this, cx| {
                    this.handle_spotlight_navigate(delta, cx);
                });
            });
            input
        });
        let spotlight_observe_subscription = cx.observe(&spotlight_input, |this, input, cx| {
            this.handle_spotlight_input_changed(&input, cx);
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
                    input
                })
            };

        let wf_checkpoint_note_input = cx.new(|cx| {
            let mut input = ComposerView::new(
                "Nhập ghi chú duyệt / hướng dẫn bổ sung (Shift+Enter xuống dòng)...",
                |_, _, _| {},
                cx,
            );
            input.set_single_line(false);
            input.set_allow_empty_submit(true);
            input.set_clear_on_submit(false);
            input
        });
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
        let ra_pin_input = make_wf_modal_input("Nhập mã PIN / token truy cập...", true, cx);
        let ra_name_input = make_wf_modal_input("VD: Mac mini Phòng làm việc...", true, cx);
        let ra_port_input = make_wf_modal_input("VD: 7420...", true, cx);
        let ra_roots_input = make_wf_modal_input(
            "Mỗi dòng hoặc phân cách dấu phẩy (để trống = không giới hạn)...",
            false,
            cx,
        );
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
            "Viết bình luận hoặc phản hồi review cho PR / MR...",
            false,
            cx,
        );
        let gf_merge_message_input =
            make_wf_modal_input("Commit message tùy chọn khi merge...", true, cx);
        let gf_branch_search_input = make_wf_modal_input("Tìm nhánh đích...", true, cx);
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
        let ext_search_input = make_wf_modal_input("Tìm kiếm Extensions...", true, cx);
        let ext_name_input = make_wf_modal_input("Handle / Slug / Tên...", true, cx);
        let ext_title_input = make_wf_modal_input("Tên hiển thị / Command / URL...", true, cx);
        let ext_desc_input = make_wf_modal_input("Mô tả / Args / JSON...", false, cx);
        let ext_body_input = make_wf_modal_input("Instructions / SKILL.md body...", false, cx);
        let ext_skills_input = make_wf_modal_input("Skills CSV / Model ID...", true, cx);
        let ext_kv_key_input = make_wf_modal_input("KEY", true, cx);
        let ext_kv_val_input = make_wf_modal_input("VALUE", true, cx);

        let wf_observe_subscriptions = vec![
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
                if this.state.active_modal != ActiveModal::GitForgeAccounts {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.gitforge.new_account_label_draft != text {
                    this.state.gitforge.new_account_label_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&gf_account_base_url_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::GitForgeAccounts {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.gitforge.new_account_base_url_draft != text {
                    this.state.gitforge.new_account_base_url_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&gf_account_token_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::GitForgeAccounts {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.gitforge.new_account_token_draft != text {
                    this.state.gitforge.new_account_token_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&gf_remote_query_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::GitForgeAccounts {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.gitforge.remote_repo_query_draft != text {
                    this.state.gitforge.remote_repo_query_draft = text;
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
                if this.state.active_modal != ActiveModal::ProjectManager {
                    return;
                }
                let text = input.read(cx).content().to_string();
                if this.state.project_manager.default_workspace_dir_draft != text {
                    this.state.project_manager.default_workspace_dir_draft = text;
                    cx.notify();
                }
            }),
            cx.observe(&ra_pin_input, |this, input, cx| {
                if this.state.active_modal != ActiveModal::RemoteAccess {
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
                if this.state.active_modal != ActiveModal::RemoteAccess {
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
                if this.state.active_modal != ActiveModal::RemoteAccess {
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
                if this.state.active_modal != ActiveModal::RemoteAccess {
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
                let (ev, rx_back) = cx
                    .background_executor()
                    .spawn(async move { (rx.recv().ok(), rx) })
                    .await;
                rx = rx_back;
                let Some(ev) = ev else {
                    break;
                };
                if this
                    .update(cx, |view, cx| view.handle_acp_event(ev, cx))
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
        let (voice_runtime, mut voice_rx) =
            DesktopVoiceRuntime::new(Arc::new(MacOsSayBackend::new()));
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
        state.voice = DesktopVoiceState::new(initial_voice_settings);
        state
            .voice
            .seed_from_snapshot(&state.snapshot.sessions, &[]);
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
            show_access_urls: false,
            copied_url: None,
            composer,
            wizard_input,
            spotlight_input,
            rename_input,
            label_name_input,
            group_name_input,
            quote_edit_input,
            wf_checkpoint_note_input,
            wf_tpl_name_input,
            wf_tpl_desc_input,
            wf_run_name_input,
            wf_run_session_title_input,
            wf_run_input_title_input,
            wf_run_input_desc_input,
            wf_step_title_input,
            wf_step_prompt_input,
            wf_run_editor_workspace_input,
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
            ra_pin_input,
            ra_name_input,
            ra_port_input,
            ra_roots_input,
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
            ext_search_input,
            ext_name_input,
            ext_title_input,
            ext_desc_input,
            ext_body_input,
            ext_skills_input,
            ext_kv_key_input,
            ext_kv_val_input,
            active_wizard_perm_id: None,
            synced_wizard_target: None,
            synced_wf_checkpoint_key: None,
            expanded_perm_args: HashSet::new(),
            deciding_ls_perm_ids: HashSet::new(),
            _wizard_observe_subscription: wizard_observe_subscription,
            _spotlight_observe_subscription: spotlight_observe_subscription,
            _wf_observe_subscriptions: wf_observe_subscriptions,
            _acp_pump_task: acp_pump_task,
            _server_ui_pump_task: server_ui_pump_task,
            _voice_event_pump_task: voice_event_pump_task,
            voice_runtime,
            voice_req_seq: 0,
            last_voice_target,
            voice_settings_modal_scroll: ScrollHandle::new(),
            focus_handle,
            modal_previous_focus: None,
            sidebar_scroll: ScrollHandle::new(),
            spotlight_scroll: ScrollHandle::new(),
            label_manager_scroll: ScrollHandle::new(),
            group_manager_scroll: ScrollHandle::new(),
            group_members_scroll: ScrollHandle::new(),
            attach_parent_scroll: ScrollHandle::new(),
            move_project_scroll: ScrollHandle::new(),
            labels_popover_scroll: ScrollHandle::new(),
            group_popover_scroll: ScrollHandle::new(),
            wf_runs_scroll: ScrollHandle::new(),
            wf_run_detail_scroll: ScrollHandle::new(),
            wf_templates_scroll: ScrollHandle::new(),
            wf_modal_scroll: ScrollHandle::new(),
            aut_schedules_scroll: ScrollHandle::new(),
            remote_access_scroll: ScrollHandle::new(),
            project_manager_scroll: ScrollHandle::new(),
            shortcuts_modal_scroll: ScrollHandle::new(),
            secondary_pane_scrolls: HashMap::new(),
            active_split_drag: None,
            inbox_list: ListState::new(0, ListAlignment::Top, px(240.0)),
            chat_list: ListState::new(0, ListAlignment::Bottom, px(320.0)),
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
            wf_prompt_guard_in_flight: HashSet::new(),
            wf_queue_guard_in_flight: HashSet::new(),
            wf_attach_submit_in_flight: false,
            workflow_refresh_generation: 0,
            automation_refresh_generation: 0,
            workspace_file_cache: Arc::new(WorkspaceFileCache::new()),
        };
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
        view
    }

    /// Reloads the workspace snapshot from disk on the background executor, clears per-session turn errors,
    /// invalidates cached Git diffs, refreshes active session messages, rescans skills, and notifies UI.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.trigger_background_reload(true, cx);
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
        let prev_visible_msgs: Vec<ChatMessage> = self.state.visible_messages().0.to_vec();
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
                let planned_voice = self.state.voice.plan_snapshot_diff_speech(
                    &self.state.snapshot.sessions,
                    &voice_perms,
                    &self.state.session_errors,
                    voice_target.as_ref(),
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
        let next_visible_msgs = self.state.visible_messages().0;
        let chat_changed = refresh_skills_and_diff
            || should_reset_chat_after_reload(
                prev_selected_id.as_deref(),
                self.state.selected_session_id.as_deref(),
                &prev_chat_rows,
                &next_chat_rows,
            )
            || prev_visible_msgs.as_slice() != next_visible_msgs;
        if chat_changed {
            self.chat_rows = next_chat_rows;
            self.chat_list.reset(self.chat_rows.len());
        }

        if self.state.chat_view_mode == ChatViewMode::Diff && refresh_skills_and_diff {
            self.sync_diff_list(true);
            if self.state.new_session_draft.is_none()
                && let Some(active_id) = self.state.selected_session_id.clone()
            {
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
            ServerUiEvent::ModelsCatalogUpdated(catalog) => {
                self.state.apply_models_catalog(catalog);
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
                if let ChatViewMode::Subagent {
                    parent_session_id,
                    subagent_id,
                } = self.state.chat_view_mode.clone()
                {
                    self.request_subagent_messages_load(parent_session_id, subagent_id, false, cx);
                }
            }
        }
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

    fn toggle_auto_approve(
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

    /// Toggles sidebar visibility and schedules a UI re-render.
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.state.toggle_sidebar();
        cx.notify();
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
            self.wf_tpl_desc_input.read(cx).focus_handle(),
            self.wf_run_name_input.read(cx).focus_handle(),
            self.wf_run_session_title_input.read(cx).focus_handle(),
            self.wf_run_input_title_input.read(cx).focus_handle(),
            self.wf_run_input_desc_input.read(cx).focus_handle(),
            self.wf_step_title_input.read(cx).focus_handle(),
            self.wf_step_prompt_input.read(cx).focus_handle(),
            self.wf_run_editor_workspace_input.read(cx).focus_handle(),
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
            self.ra_pin_input.read(cx).focus_handle(),
            self.ra_name_input.read(cx).focus_handle(),
            self.ra_port_input.read(cx).focus_handle(),
            self.ra_roots_input.read(cx).focus_handle(),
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

    fn restore_previous_focus(&mut self, window: &mut Window, cx: &App) {
        let composer_handle = self.composer.read(cx).focus_handle();
        let target = match self.modal_previous_focus.take() {
            Some(prev)
                if prev == *composer_handle
                    && (matches!(
                        self.state.chat_view_mode,
                        ChatViewMode::Workflows
                            | ChatViewMode::PullRequests
                            | ChatViewMode::Extensions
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

    fn refresh_spotlight_if_open(&mut self) {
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
        if should_reset_chat_after_reload(
            prev_selected_id.as_deref(),
            self.state.selected_session_id.as_deref(),
            &prev_chat_rows,
            &next_chat_rows,
        ) {
            self.chat_rows = next_chat_rows;
            self.chat_list.reset(self.chat_rows.len());
        }

        if self.state.chat_view_mode == ChatViewMode::Diff {
            let selection_changed = prev_selected_id != self.state.selected_session_id;
            self.sync_diff_list(selection_changed);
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

    fn open_spotlight_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.capture_previous_focus(window, cx);
        self.state.open_modal(ActiveModal::Spotlight);
        self.spotlight_input.update(cx, |input, cx| {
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
        if let Some(ix) = self.state.spotlight.selected_row_index {
            self.spotlight_scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    fn handle_spotlight_navigate(&mut self, delta: i32, cx: &mut Context<Self>) {
        if self.state.active_modal != ActiveModal::Spotlight {
            return;
        }
        self.state.move_spotlight_selection(delta);
        if let Some(ix) = self.state.spotlight.selected_row_index {
            self.spotlight_scroll.scroll_to_item(ix);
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
        self.execute_spotlight_item(item, window, cx);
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
                self.update_selection_and_notify(cx, move |state| {
                    state.select_group_from_spotlight(&group_id, &project_name);
                });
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
                    SpotlightActionKind::RescanExtensions => {
                        self.open_extensions_view(self.state.extensions.active_tab, true, cx);
                    }
                    SpotlightActionKind::ToggleVoiceMode => {
                        self.close_active_modal_without_focus(cx);
                        self.handle_toggle_voice_enabled(cx);
                        self.restore_previous_focus(window, cx);
                    }
                    SpotlightActionKind::OpenVoiceSettings => {
                        self.close_active_modal_without_focus(cx);
                        self.open_voice_settings_modal(window, cx);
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

    fn mutate_session_pin(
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

    fn open_label_manager_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn open_group_manager_modal(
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

    fn start_edit_group(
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

    fn mutate_session_group(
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

    fn open_attach_parent_modal(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        self.state
            .open_modal(ActiveModal::AttachParent { session_id });
        window.focus(&self.focus_handle);
        cx.notify();
    }

    fn mutate_session_parent(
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

    fn start_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn cancel_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn submit_inline_rename(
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

    fn mutate_session_lifecycle(
        &mut self,
        session_id: String,
        raw_state: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    fn toggle_session_label(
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

    fn open_move_project_modal(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        self.state
            .open_modal(ActiveModal::MoveProject { session_id });
        window.focus(&self.focus_handle);
        cx.notify();
    }

    fn confirm_move_project(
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

    fn open_delete_session_modal(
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

    fn confirm_delete_session(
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
        let focused_composing = [
            &self.composer,
            &self.wizard_input,
            &self.spotlight_input,
            &self.rename_input,
            &self.label_name_input,
            &self.group_name_input,
            &self.quote_edit_input,
            &self.wf_checkpoint_note_input,
            &self.wf_tpl_name_input,
            &self.wf_tpl_desc_input,
            &self.wf_run_name_input,
            &self.wf_run_session_title_input,
            &self.wf_run_input_title_input,
            &self.wf_run_input_desc_input,
            &self.wf_step_title_input,
            &self.wf_step_prompt_input,
            &self.wf_run_editor_workspace_input,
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
            &self.ra_pin_input,
            &self.ra_name_input,
            &self.ra_port_input,
            &self.ra_roots_input,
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
        ]
        .into_iter()
        .any(|input| {
            let view = input.read(cx);
            view.focus_handle().is_focused(window) && view.is_composing_ime()
        });
        let mods = event.keystroke.modifiers;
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
            match resolve_root_escape_action(
                focused_composing,
                &self.state.active_modal,
                self.state.inline_rename.is_some(),
                self.state.active_header_popover,
                &self.state.chat_view_mode,
            ) {
                RootEscapeAction::Ignore => {}
                RootEscapeAction::None => {
                    if self.state.chat_view_mode == ChatViewMode::Workflows
                        && self.state.workflows.tab == WorkflowTab::Runs
                        && self.active_step_editor_target()
                            == Some(WorkflowStepEditorTarget::RunEditor)
                    {
                        self.handle_wf_run_editor_cancel(window, cx);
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

    pub(crate) fn sync_chat_list_reset(&mut self) {
        let next_rows = self.state.build_chat_rows();
        let count = next_rows.len();
        self.chat_rows = next_rows;
        self.chat_list.reset(count);
    }

    fn sync_diff_list(&mut self, force_reset: bool) {
        let next_rows = self.state.build_diff_rows();
        if force_reset || next_rows != self.diff_rows {
            let count = next_rows.len();
            self.diff_rows = next_rows;
            self.diff_list.reset(count);
        }
    }

    fn request_diff_summary_load(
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
        match &self.state.chat_view_mode {
            ChatViewMode::Chat | ChatViewMode::Subagent { .. } => {
                self.sync_chat_list_reset();
                cx.notify();
            }
            ChatViewMode::Diff => {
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
        }
    }

    fn handle_set_diff_filter(&mut self, filter: DiffFilter, cx: &mut Context<Self>) {
        if self.state.set_diff_filter(filter) {
            self.sync_diff_list(true);
            cx.notify();
        }
    }

    fn handle_toggle_diff_file(&mut self, path: String, cx: &mut Context<Self>) {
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

    fn handle_retry_diff_file(&mut self, path: String, cx: &mut Context<Self>) {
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
        }
        let draft_agent = self
            .state
            .new_session_draft
            .as_ref()
            .map(|draft| draft.agent_type.clone());
        let placeholder = composer_placeholder(draft_agent, &eligibility);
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

    fn handle_acp_event(&mut self, event: AcpEvent, cx: &mut Context<Self>) {
        let created_session_id = match &event {
            AcpEvent::SessionCreated { session_id, .. } => Some(session_id.clone()),
            _ => None,
        };
        let completed_session_id = match &event {
            AcpEvent::TurnCompleted { session_id, .. } => Some(session_id.clone()),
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
        let prev_load_error = self.state.load_error.clone();
        let prev_selected_id_before_event = self.state.selected_session_id.clone();
        // Chips belonging to the draft that just became a session are consumed
        // by the create flow (uploads are Bound via the on_created callback).
        let draft_key_before_create = created_session_id
            .as_ref()
            .and_then(|_| current_attachment_draft_key(&self.state));
        let effect = self.state.apply_acp_event(event, now_ms);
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

    fn handle_set_draft_agent_type(&mut self, agent: AgentType, cx: &mut Context<Self>) {
        let supported = agent_supports_images(&agent);
        let model_locked = agent_model_locked(&agent);
        self.state.set_draft_agent_type(agent);
        if model_locked {
            self.state.draft_selected_model = None;
            self.state.model_picker_open = false;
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
            let focus_handle = self.composer.read(cx).focus_handle().clone();
            window.focus(&focus_handle);
        } else {
            self.state.load_error =
                Some("Không thể tạo phiên con cho phiên không có workspace hợp lệ.".to_string());
        }
        cx.notify();
    }

    fn handle_begin_branch_session_draft(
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

    fn handle_cancel_new_session_draft(&mut self, cx: &mut Context<Self>) {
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

    fn submit_attach_run(&mut self, prompt: String, window: &mut Window, cx: &mut Context<Self>) {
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

    fn submit_prompt(&mut self, prompt: String, window: &mut Window, cx: &mut Context<Self>) {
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
            self.submit_attach_run(composed_prompt, window, cx);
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
        self.state.mark_draft_submitting();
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
                    if let Some(active_draft) = &mut view.state.new_session_draft {
                        active_draft.submitting = false;
                    }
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
            self.state.load_error =
                Some("Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh.".to_string());
            self.restore_composer_prompt_preserving_draft(&prompt, cx);
            self.sync_composer_state(cx);
            cx.notify();
            return;
        }

        if let Some(branch_source) = draft.branch_source.clone() {
            let Some(store) = self.settings_store.clone() else {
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

            self.state.mark_draft_submitting();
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
                        if let Some(active_draft) = &mut view.state.new_session_draft {
                            active_draft.submitting = false;
                        }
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
                if let Some(active_draft) = &mut self.state.new_session_draft {
                    active_draft.submitting = false;
                }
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

        self.state.mark_draft_submitting();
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
            if let Some(active_draft) = &mut self.state.new_session_draft {
                active_draft.submitting = false;
            }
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
        let acp = Arc::clone(&self.acp);
        let paths = self.paths.clone();
        let store = self.settings_store.clone();
        let now_ms = now_epoch_ms();
        let sid_bg = session_id.clone();
        let prompt_bg = prompt.clone();
        let model_bg = dispatch_model;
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
                            model: model_bg,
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
        let Some(store) = self.settings_store.clone() else {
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
        let draft_key = current_attachment_draft_key(&self.state);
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
                            if let Some(key) = draft_key_bg.as_deref() {
                                view.state.attachments.clear_key(key);
                            }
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
                    view.state.streaming_turns.insert(
                        sid_bg.clone(),
                        StreamingTurn {
                            user_prompt: queued_on_err.prompt,
                            assistant_text: String::new(),
                            thinking_text: String::new(),
                            activity: String::new(),
                            started_at_ms: now_ms,
                            attachments: Vec::new(),
                        },
                    );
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
                            view.state.streaming_turns.insert(
                                sid_done.clone(),
                                StreamingTurn {
                                    user_prompt: queued_prompt.clone(),
                                    assistant_text: String::new(),
                                    thinking_text: String::new(),
                                    activity: String::new(),
                                    started_at_ms: now_ms,
                                    attachments: resolved
                                        .iter()
                                        .map(|item| item.attachment.clone())
                                        .collect(),
                                },
                            );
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
    fn handle_pick_attachment_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    fn handle_insert_at_mention_trigger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    fn handle_external_file_drop(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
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

    /// Composer content/cursor observer: drives the `@` mention popup.
    fn handle_composer_content_changed(
        &mut self,
        composer: &Entity<ComposerView>,
        cx: &mut Context<Self>,
    ) {
        let (content, cursor) = {
            let view = composer.read(cx);
            (view.content().to_string(), view.cursor_offset())
        };
        let mut fetch_seq: Option<u64> = None;
        let mut capture = false;
        {
            let popup = &mut self.state.attachments.at_mention;
            match extract_active_at_mention_query(&content, cursor) {
                Some(query) => {
                    let query_text = query.query.clone();
                    let same_query = popup.query.as_ref().map(|prev| prev.query.as_str())
                        == Some(query_text.as_str());
                    popup.query = Some(query);
                    capture = true;
                    if !(same_query
                        && (popup.loading || !popup.items.is_empty() || popup.error.is_some()))
                    {
                        popup.loading = true;
                        popup.error = None;
                        popup.request_seq = popup.request_seq.saturating_add(1);
                        fetch_seq = Some(popup.request_seq);
                    }
                }
                None => {
                    if popup.query.is_some() {
                        popup.dismiss();
                    }
                }
            }
        }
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

    /// Up/Down inside the `@` popup (routed via composer popup capture).
    fn handle_at_mention_navigate(&mut self, delta: i32, cx: &mut Context<Self>) {
        self.state.attachments.at_mention.move_selection(delta);
        cx.notify();
    }

    /// Enter/Tab/click inside the `@` popup: replaces `@query` with `@relPath `
    /// and attaches the workspace file as a composer chip.
    fn handle_at_mention_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        let active = self.state.attachments.at_mention.query.clone();
        let entry = self.state.attachments.at_mention.selected_entry().cloned();
        let (Some(query), Some(entry)) = (active, entry) else {
            self.state.attachments.at_mention.dismiss();
            self.composer.update(cx, |composer, _cx| {
                composer.set_popup_capture(false);
            });
            cx.notify();
            return;
        };

        let content = self.composer.read(cx).content().to_string();
        let (new_text, new_cursor) = apply_at_mention_selection(&content, &query, &entry.rel_path);
        let old_len = content.len();
        self.composer.update(cx, |composer, cx| {
            composer.replace_byte_range(0..old_len, &new_text, Some(new_cursor), cx);
        });

        if let Some(key) = current_attachment_draft_key(&self.state) {
            let existing = self.state.attachments.items_for_key(&key).to_vec();
            if !has_workspace_attachment_for(&existing, &entry.rel_path) {
                let item = ComposerAttachmentItem::ready_workspace(0, &entry);
                if self.state.attachments.add_ready_item(&key, item).is_err() {
                    self.report_attachment_error(format!(
                        "Tối đa {} tệp đính kèm mỗi tin nhắn",
                        agent_desk_core::attachments::MAX_PROMPT_ATTACHMENTS
                    ));
                }
            }
        }

        self.state.attachments.at_mention.dismiss();
        self.composer.update(cx, |composer, _cx| {
            composer.set_popup_capture(false);
        });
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

    fn handle_toggle_agent_picker(&mut self, cx: &mut Context<Self>) {
        if !self.state.composer_eligibility().is_editable()
            || self.state.new_session_draft.is_some()
        {
            return;
        }
        self.state.toggle_agent_picker();
        cx.notify();
    }

    fn handle_set_session_target_agent(&mut self, agent: AgentType, cx: &mut Context<Self>) {
        let Some(sid) = self.state.selected_session_id.clone() else {
            return;
        };
        self.state.set_session_target_agent(&sid, agent);
        self.sync_composer_state(cx);
        cx.notify();
    }

    fn handle_toggle_model_picker(&mut self, cx: &mut Context<Self>) {
        if !self.state.composer_eligibility().is_editable()
            || agent_model_locked(&self.active_composer_agent_type())
        {
            return;
        }
        self.state.toggle_model_picker();
        cx.notify();
    }

    fn handle_refresh_models(&mut self, cx: &mut Context<Self>) {
        if self.state.models_refreshing {
            return;
        }
        let probe_workspace = if let Some(draft) = &self.state.new_session_draft {
            let p = draft.workspace_path.trim();
            (!p.is_empty()).then(|| p.to_string())
        } else if let Some(sess) = self.state.active_session() {
            let p = sess.workspace_path.trim();
            (!p.is_empty()).then(|| p.to_string())
        } else {
            None
        }
        .or_else(|| {
            self.state
                .snapshot
                .projects
                .iter()
                .map(|p| p.path.trim().to_string())
                .find(|p| !p.is_empty())
        });

        self.state.models_refreshing = true;
        self.state.models_refresh_error = None;
        cx.notify();

        let acp = Arc::clone(&self.acp);
        let store = self.settings_store.clone();
        let server_handle = self.server_handle.clone();
        let task = cx.background_executor().spawn(async move {
            let catalog = acp.refresh_models(probe_workspace.as_deref());
            let mut save_error = None;
            if let Some(store) = store.as_deref()
                && let Err(err) = save_cached_model_catalog(store, &catalog)
            {
                save_error = Some(format!("Không thể lưu cache model: {err}"));
            }
            if let Some(handle) = server_handle.as_deref() {
                handle.update_models_catalog(catalog.clone());
            }
            (catalog, save_error)
        });
        cx.spawn(async move |this, cx| {
            let (catalog, save_error) = task.await;
            let _ = this.update(cx, |view, cx| {
                view.state.models_refreshing = false;
                view.state.models_refresh_error = save_error;
                view.state.apply_models_catalog(catalog);
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_select_model(&mut self, model_id: Option<String>, cx: &mut Context<Self>) {
        self.state.set_model_for_active(model_id);
        cx.notify();
    }

    fn handle_toggle_skill_picker(&mut self, cx: &mut Context<Self>) {
        if !self.state.composer_eligibility().is_editable() {
            return;
        }
        self.state.toggle_skill_picker();
        cx.notify();
    }

    fn handle_select_skill(
        &mut self,
        skill_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composer.update(cx, |composer, cx| {
            composer.insert_skill_command(&skill_name, cx);
        });
        self.apply_skill_model_binding_on_select(&skill_name, cx);
        self.state.close_composer_pickers();
        let focus_handle = self.composer.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    fn handle_close_composer_pickers(&mut self, cx: &mut Context<Self>) {
        self.state.close_composer_pickers();
        cx.notify();
    }

    fn handle_toggle_workflow_attach_popover(&mut self, cx: &mut Context<Self>) {
        if is_workflow_attach_disabled(&self.state) {
            return;
        }
        self.state.toggle_workflow_attach_popover();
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

    fn handle_close_subagent(&mut self, cx: &mut Context<Self>) {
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

    fn toggle_idle_subagents_card(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if !self.expanded_idle_subagents_sessions.remove(session_id) {
            self.expanded_idle_subagents_sessions
                .insert(session_id.to_string());
        }
        cx.notify();
    }

    fn toggle_finished_subagents_fold(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if !self.expanded_finished_subagents_sessions.remove(session_id) {
            self.expanded_finished_subagents_sessions
                .insert(session_id.to_string());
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

    fn flush_wizard_input_to_draft(&mut self, cx: &Context<Self>) {
        let text = self.wizard_input.read(cx).content().to_string();
        let _ = self.sync_active_wizard_text(text);
    }

    fn sync_wizard_input_to_active_step(&mut self, cx: &mut Context<Self>) {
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

    fn handle_toggle_question_option(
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

    fn handle_step_question(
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

    fn handle_submit_question_answers(&mut self, perm_id: &str, cx: &mut Context<Self>) {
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

    fn handle_permission_decision(&mut self, perm_id: &str, allow: bool, cx: &mut Context<Self>) {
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

    fn handle_load_more_messages(&mut self, cx: &mut Context<Self>) {
        let old_len = self.chat_rows.len();
        self.state.load_more_messages();
        let next_rows = self.state.build_chat_rows();
        let new_len = next_rows.len();
        self.chat_rows = next_rows;
        if let Some((range, count)) = chat_load_more_splice(old_len, new_len) {
            self.chat_list.splice(range, count);
        } else {
            self.chat_list.reset(new_len);
        }
        cx.notify();
    }

    fn handle_toggle_thinking(&mut self, row_ix: usize, msg_id: &str, cx: &mut Context<Self>) {
        self.state.toggle_thinking(msg_id);
        if row_ix < self.chat_rows.len() {
            self.chat_list.splice(row_ix..row_ix + 1, 1);
        }
        cx.notify();
    }

    fn handle_toggle_tool(&mut self, row_ix: usize, msg_id: &str, cx: &mut Context<Self>) {
        self.state.toggle_tool(msg_id);
        if row_ix < self.chat_rows.len() {
            self.chat_list.splice(row_ix..row_ix + 1, 1);
        }
        cx.notify();
    }

    fn handle_toggle_all_thinking(&mut self, cx: &mut Context<Self>) {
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
            self.sync_chat_list_reset();
        }
        if self.state.chat_view_mode == ChatViewMode::Diff {
            let selection_changed = self.state.selected_session_id != prev_session_id
                || was_draft != self.state.new_session_draft.is_some();
            self.sync_diff_list(selection_changed);
            if self.state.new_session_draft.is_none()
                && let Some(active_id) = self.state.selected_session_id.clone()
            {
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

    fn render_sidebar(&self, cx: &mut Context<Self>) -> Div {
        let all_row = sidebar_filter_row(
            "filter-all-sessions",
            "Tất cả phiên",
            self.state.snapshot.sessions.len(),
            self.state.selected_project.is_none()
                && !matches!(
                    self.state.chat_view_mode,
                    ChatViewMode::Workflows | ChatViewMode::PullRequests
                ),
            None,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.update_selection_and_notify(cx, |state| {
                if matches!(
                    state.chat_view_mode,
                    ChatViewMode::Workflows | ChatViewMode::PullRequests
                ) {
                    state.set_chat_view_mode(ChatViewMode::Chat);
                }
                state.select_project(None);
            });
        }));

        let open_pr_count = self.state.gitforge.open_pr_count;
        let is_prs_mode = self.state.chat_view_mode == ChatViewMode::PullRequests;
        let pr_dot = (open_pr_count > 0).then_some(0x3b82f6);
        let prs_row = sidebar_filter_row(
            "sidebar-prs-btn",
            "PR / MR",
            open_pr_count,
            is_prs_mode,
            pr_dot,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.open_pull_requests_view(true, cx);
        }));

        let ext_badge_count = self.state.extensions.total_badge_count();
        let is_ext_mode = self.state.chat_view_mode == ChatViewMode::Extensions;
        let ext_row = sidebar_filter_row(
            "sidebar-ext-btn",
            "Extensions",
            ext_badge_count,
            is_ext_mode,
            (ext_badge_count > 0).then_some(0xa855f7),
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.open_extensions_view(this.state.extensions.active_tab, false, cx);
        }));

        let active_wf_count = self.state.active_workflow_runs_count();
        let is_workflows_mode = self.state.chat_view_mode == ChatViewMode::Workflows;
        let has_waiting_cp = self
            .state
            .workflows
            .runs
            .iter()
            .any(|run| run.status == WorkflowRunStatus::WaitingCheckpoint);
        let wf_dot = if self.state.workflows.offline_unavailable {
            Some(0x71717a)
        } else if has_waiting_cp {
            Some(0xf59e0b)
        } else if active_wf_count > 0 {
            Some(0x22c55e)
        } else {
            None
        };
        let workflows_row = sidebar_filter_row(
            "sidebar-workflows-btn",
            "Workflows",
            active_wf_count,
            is_workflows_mode,
            wf_dot,
        )
        .on_click(cx.listener(|this, _event, window, cx| {
            this.handle_open_workflows(WorkflowTab::Runs, None, window, cx);
        }));

        let scroll_body = div()
            .id("sidebar-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.sidebar_scroll)
            .p(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(14.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(all_row)
                            .child(workflows_row)
                            .child(prs_row)
                            .child(ext_row),
                    )
                    .child(self.render_sidebar_projects(cx))
                    .child(self.render_sidebar_lifecycles(cx))
                    .child(self.render_sidebar_labels(cx)),
            );

        div()
            .w(px(240.0))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(0x18181b))
            .border_r_1()
            .border_color(rgb(0x27272a))
            .flex()
            .flex_col()
            .child(self.render_sidebar_header(cx))
            .child(scroll_body)
            .child(self.render_sidebar_server_status(cx))
    }

    fn render_sidebar_server_status(&self, cx: &mut Context<Self>) -> Div {
        let model = server_footer_model(
            &self.server_status,
            &self.access_urls,
            self.keep_awake_enabled,
        );
        let dot_color = if model.is_running { 0x22c55e } else { 0xf59e0b };
        let primary_text_color = if model.is_running { 0xd4d4d8 } else { 0xfcd34d };

        let (badge_border, badge_bg, badge_text_color) = match &self.server_status {
            ServerRuntimeStatus::Running {
                auth_enabled: true, ..
            } => (
                rgb_alpha(0x22c55e, 0x55),
                rgb_alpha(0x22c55e, 0x22),
                rgb(0x4ade80),
            ),
            ServerRuntimeStatus::Running {
                auth_enabled: false,
                ..
            } => (rgb(0x3f3f46), rgb(0x27272a), rgb(0xa1a1aa)),
            ServerRuntimeStatus::Failed(_) => (
                rgb_alpha(0xf59e0b, 0x66),
                rgb_alpha(0xf59e0b, 0x24),
                rgb(0xfbbf24),
            ),
        };

        let mut url_stack = div().flex().flex_1().min_w_0().flex_col().child(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(rgb(primary_text_color))
                .child(model.primary_text),
        );
        if !model.primary_label.is_empty() {
            url_stack = url_stack.child(
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_size(px(10.0))
                    .text_color(rgb(0x71717a))
                    .child(model.primary_label),
            );
        }

        let left = div()
            .flex()
            .flex_1()
            .min_w_0()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(rgb(dot_color)),
            )
            .child(url_stack);

        let badge = div()
            .flex_shrink_0()
            .px(px(5.0))
            .py(px(1.0))
            .rounded(px(999.0))
            .border_1()
            .border_color(badge_border)
            .bg(badge_bg)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(badge_text_color)
            .child(model.badge_text);

        let copy_button_colors = |is_copied: bool| {
            if is_copied {
                (
                    rgb_alpha(0x22c55e, 0x66),
                    rgb_alpha(0x22c55e, 0x22),
                    rgb(0x4ade80),
                )
            } else {
                (rgb(0x3f3f46), rgb(0x27272a), rgb(0xd4d4d8))
            }
        };

        let mut row1_right = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .flex_shrink_0();

        if let Some(primary_url) = model.primary_url.clone() {
            let is_copied = self.copied_url.as_deref() == Some(primary_url.as_str());
            let (copy_border, copy_bg, copy_text) = copy_button_colors(is_copied);
            let copy_url = primary_url.clone();
            row1_right = row1_right.child(
                div()
                    .id("sidebar-copy-primary-url")
                    .cursor_pointer()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(copy_border)
                    .bg(copy_bg)
                    .hover(|style| style.bg(rgb(0x3f3f46)))
                    .text_xs()
                    .text_color(copy_text)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.copy_access_url(copy_url.clone(), cx);
                    }))
                    .child(if is_copied { "Đã chép" } else { "Copy" }),
            );
        }
        row1_right = row1_right.child(badge);
        if matches!(self.tunnel_state, TunnelState::Running { .. }) {
            row1_right = row1_right.child(
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(rgb_alpha(0x22c55e, 0x55))
                    .bg(rgb_alpha(0x22c55e, 0x22))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x4ade80))
                    .child("Tunnel"),
            );
        }

        let row1 = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(left)
            .child(row1_right);

        let mut footer = div()
            .flex_shrink_0()
            .border_t_1()
            .border_color(rgb(0x27272a))
            .px(px(10.0))
            .py(px(8.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(row1);

        if self.show_access_urls
            && model.has_multiple_urls
            && model.is_running
            && !self.access_urls.is_empty()
        {
            let mut sorted_urls: Vec<&AccessEndpoint> = self.access_urls.iter().collect();
            sorted_urls.sort_by_key(|ep| access_url_priority(ep.kind));

            let mut url_panel = div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(6.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(0x27272a))
                .bg(rgb(0x111113));

            for (idx, endpoint) in sorted_urls.into_iter().enumerate() {
                let is_copied = self.copied_url.as_deref() == Some(endpoint.url.as_str());
                let (copy_border, copy_bg, copy_text) = copy_button_colors(is_copied);
                let url_to_copy = endpoint.url.clone();
                let ep_row = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xa1a1aa))
                            .child(endpoint.label.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(0xd4d4d8))
                            .child(endpoint.url.clone()),
                    )
                    .child(
                        div()
                            .id(("sidebar-copy-access-url", idx))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(copy_border)
                            .bg(copy_bg)
                            .hover(|style| style.bg(rgb(0x3f3f46)))
                            .text_xs()
                            .text_color(copy_text)
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.copy_access_url(url_to_copy.clone(), cx);
                            }))
                            .child(if is_copied { "Đã chép" } else { "Copy" }),
                    );
                url_panel = url_panel.child(ep_row);
            }

            footer = footer.child(url_panel);
        }

        let (awake_border, awake_bg, awake_text, awake_dot) = if self.keep_awake_pending {
            (rgb(0x3f3f46), rgb(0x27272a), rgb(0xa1a1aa), 0x71717a)
        } else if model.keep_awake_enabled {
            (
                rgb_alpha(0xf59e0b, 0x66),
                rgb_alpha(0xf59e0b, 0x22),
                rgb(0xfcd34d),
                0xf59e0b,
            )
        } else {
            (rgb(0x3f3f46), rgb(0x27272a), rgb(0xa1a1aa), 0x52525b)
        };

        let keep_awake_label = if self.keep_awake_pending {
            "Đang đổi...".to_string()
        } else {
            model.keep_awake_label
        };

        let mut keep_awake_btn = div()
            .id("sidebar-keep-awake-toggle")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(999.0))
            .border_1()
            .border_color(awake_border)
            .bg(awake_bg)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(awake_text)
            .child(
                div()
                    .w(px(6.0))
                    .h(px(6.0))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(rgb(awake_dot)),
            )
            .child(keep_awake_label);

        if !self.keep_awake_pending {
            keep_awake_btn = keep_awake_btn
                .cursor_pointer()
                .hover(|style| {
                    if model.keep_awake_enabled {
                        style.bg(rgb_alpha(0xf59e0b, 0x33))
                    } else {
                        style.bg(rgb(0x3f3f46))
                    }
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.toggle_keep_awake(cx);
                }));
        }

        let global_auto_enabled = self.state.auto_approve.global;
        let auto_approve_label = if self.auto_approve_pending {
            "Đang đổi..."
        } else {
            global_auto_approve_label(global_auto_enabled)
        };
        let auto_approve_btn = auto_approve_pill_base(
            "sidebar-auto-approve-toggle",
            auto_approve_label,
            self.auto_approve_pending,
            global_auto_enabled,
            false,
        )
        .when(!self.auto_approve_pending, |pill| {
            pill.on_click(cx.listener(move |this, _event, _window, cx| {
                this.toggle_auto_approve(AutoApproveScope::Global, None, !global_auto_enabled, cx);
            }))
        });

        let mut row2 = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(keep_awake_btn)
            .child(auto_approve_btn)
            .child(
                div()
                    .id("sidebar-open-remote-access")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(0x3b82f6))
                    .bg(rgb_alpha(0x2563eb, 0x22))
                    .hover(|style| style.bg(rgb_alpha(0x2563eb, 0x35)))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x93c5fd))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.open_remote_access_modal(window, cx);
                    }))
                    .child("QR & Cài đặt"),
            )
            .child(self.render_voice_header_controls("sidebar", cx));

        if model.has_multiple_urls {
            let toggle_text = if self.show_access_urls {
                "Link ▴"
            } else {
                "Link ▾"
            };
            row2 = row2.child(
                div()
                    .id("sidebar-toggle-access-urls")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x27272a))
                    .hover(|style| style.bg(rgb(0x3f3f46)))
                    .text_xs()
                    .text_color(rgb(0xd4d4d8))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.show_access_urls = !this.show_access_urls;
                        cx.notify();
                    }))
                    .child(toggle_text),
            );
        }

        footer.child(row2)
    }

    fn render_sidebar_header(&self, cx: &mut Context<Self>) -> Div {
        div()
            .h(px(52.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(AppInfo::default().name),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_shrink_0()
                    .child(
                        header_button("sidebar-reload-btn", "Tải lại", false).on_click(
                            cx.listener(|this, _event, _window, cx| {
                                this.reload(cx);
                            }),
                        ),
                    )
                    .child(header_button("sidebar-collapse-btn", "«", false).on_click(
                        cx.listener(|this, _event, _window, cx| {
                            this.toggle_sidebar(cx);
                        }),
                    )),
            )
    }

    fn render_sidebar_projects(&self, cx: &mut Context<Self>) -> Div {
        let projects = self.state.project_entries();
        let selected_project_key = self
            .state
            .selected_project
            .as_deref()
            .map(|name| name.trim().to_lowercase());
        let group_counts = group_usage_counts(&self.state);

        let active_clones = self
            .state
            .project_clone_jobs
            .iter()
            .filter(|j| j.status == ProjectCloneStatus::Cloning)
            .count();
        let proj_hdr = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(section_heading("Dự án"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .when(active_clones > 0, |el| {
                        el.child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(999.0))
                                .bg(rgb_alpha(0x2563eb, 0x33))
                                .text_size(px(10.0))
                                .text_color(rgb(0x93c5fd))
                                .child(format!("↓{active_clones}")),
                        )
                    })
                    .child(
                        div()
                            .id("sidebar-add-project-btn")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgb(0x27272a))
                            .hover(|s| s.bg(rgb(0x3f3f46)))
                            .cursor_pointer()
                            .text_size(px(10.0))
                            .text_color(rgb(0xe4e4e7))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.open_project_manager_modal(
                                    ProjectManagerTab::ImportLocal,
                                    window,
                                    cx,
                                );
                            }))
                            .child("+ Thêm"),
                    )
                    .child(
                        div()
                            .id("sidebar-manage-projects-btn")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgb(0x27272a))
                            .hover(|s| s.bg(rgb(0x3f3f46)))
                            .cursor_pointer()
                            .text_size(px(10.0))
                            .text_color(rgb(0xd4d4d8))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.open_project_manager_modal(
                                    ProjectManagerTab::ManageAndEditors,
                                    window,
                                    cx,
                                );
                            }))
                            .child("Quản lý"),
                    ),
            );
        let mut section = div().flex().flex_col().gap(px(4.0)).child(proj_hdr);

        if projects.is_empty() {
            return section.child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_xs()
                    .text_color(rgb(0x71717a))
                    .child("Chưa có dự án"),
            );
        }

        for (idx, entry) in projects.into_iter().enumerate() {
            let is_selected = selected_project_key
                .as_deref()
                .is_some_and(|key| key == entry.name.trim().to_lowercase());
            let project_name = entry.name.clone();
            section = section.child(
                sidebar_filter_row(
                    ("sidebar-project", idx),
                    entry.name.clone(),
                    entry.session_count,
                    is_selected,
                    None,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    let project = project_name.clone();
                    this.update_selection_and_notify(cx, move |state| {
                        state.select_project(Some(project));
                    });
                })),
            );

            if is_selected {
                let groups = self.state.groups_for_project_name(&entry.name);
                let resolved_project_id = self.state.resolve_project_id_for_name(&entry.name);
                let project_ws_path = self
                    .state
                    .snapshot
                    .projects
                    .iter()
                    .find(|p| p.name.trim().eq_ignore_ascii_case(entry.name.trim()))
                    .map(|p| p.path.clone())
                    .filter(|p| !p.trim().is_empty());

                let mut quick_actions = div()
                    .ml(px(10.0))
                    .mb(px(2.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.0));
                if let Some(ws) = project_ws_path.clone() {
                    if !self.state.editors.editors.is_empty() {
                        let ws_ed = ws.clone();
                        quick_actions = quick_actions.child(
                            div()
                                .id("sidebar-proj-open-editor-btn")
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(rgb(0x27272a))
                                .hover(|s| s.bg(rgb(0x3f3f46)))
                                .cursor_pointer()
                                .text_size(px(10.0))
                                .text_color(rgb(0xe4e4e7))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.handle_open_project_in_editor(ws_ed.clone(), None, cx);
                                }))
                                .child("Editor"),
                        );
                    }
                    let ws_fd = ws.clone();
                    quick_actions = quick_actions.child(
                        div()
                            .id("sidebar-proj-open-finder-btn")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgb(0x27272a))
                            .hover(|s| s.bg(rgb(0x3f3f46)))
                            .cursor_pointer()
                            .text_size(px(10.0))
                            .text_color(rgb(0xd4d4d8))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.handle_open_folder(ws_fd.clone(), cx);
                            }))
                            .child("Finder"),
                    );
                }
                let hide_target = ProjectDeleteTarget {
                    name: entry.name.clone(),
                    path: project_ws_path.unwrap_or_default(),
                    project_id: resolved_project_id.clone(),
                };
                quick_actions = quick_actions.child(
                    div()
                        .id("sidebar-proj-hide-btn")
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(rgb(0x27272a))
                        .hover(|s| s.bg(rgb(0x3f3f46)))
                        .cursor_pointer()
                        .text_size(px(10.0))
                        .text_color(rgb(0xfca5a5))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            cx.stop_propagation();
                            this.open_project_manager_modal(
                                ProjectManagerTab::ManageAndEditors,
                                window,
                                cx,
                            );
                            this.state.project_manager.confirm_hide_project =
                                Some(hide_target.clone());
                            cx.notify();
                        }))
                        .child("Ẩn"),
                );
                section = section.child(quick_actions);

                let mut sub_header = div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x71717a))
                            .child("Nhóm"),
                    );
                if let Some(pid) = resolved_project_id {
                    sub_header = sub_header.child(
                        div()
                            .id("sidebar-manage-groups-btn")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgb(0x27272a))
                            .hover(|style| style.bg(rgb(0x3f3f46)))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(rgb(0xd4d4d8))
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.open_group_manager_modal(pid.clone(), window, cx);
                            }))
                            .child("Quản lý"),
                    );
                }

                let mut group_tree = div()
                    .ml(px(10.0))
                    .pl(px(8.0))
                    .mt(px(2.0))
                    .mb(px(4.0))
                    .border_l_1()
                    .border_color(rgb(0x27272a))
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(sub_header);

                if groups.is_empty() {
                    group_tree = group_tree.child(
                        div()
                            .px(px(6.0))
                            .py(px(3.0))
                            .text_xs()
                            .text_color(rgb(0x71717a))
                            .child("Chưa có nhóm"),
                    );
                } else {
                    for (g_idx, grp) in groups.into_iter().enumerate() {
                        let g_active =
                            self.state.selected_group_id.as_deref() == Some(grp.id.as_str());
                        let g_count = group_counts.get(&grp.id).copied().unwrap_or(0);
                        let gid = grp.id.clone();
                        group_tree = group_tree.child(
                            sidebar_filter_row(
                                ("sidebar-group", g_idx),
                                grp.name.clone(),
                                g_count,
                                g_active,
                                Some(0x06b6d4),
                            )
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    let target_gid = (!g_active).then(|| gid.clone());
                                    this.update_selection_and_notify(cx, move |state| {
                                        state.select_group(target_gid);
                                    });
                                },
                            )),
                        );
                    }
                }

                section = section.child(group_tree);
            }
        }

        if selected_project_key.is_none() && !self.state.snapshot.groups.is_empty() {
            section = section.child(
                div()
                    .px(px(8.0))
                    .pt(px(2.0))
                    .text_xs()
                    .text_color(rgb(0x71717a))
                    .child("Chọn một dự án ở trên để lọc theo Nhóm."),
            );
        }

        section
    }

    fn render_sidebar_lifecycles(&self, cx: &mut Context<Self>) -> Div {
        let mut section = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(section_heading("Vòng đời"));

        for (idx, (lc, count)) in self.state.lifecycle_counts().into_iter().enumerate() {
            let is_selected = self.state.selected_lifecycle == Some(lc);
            section = section.child(
                sidebar_filter_row(
                    ("sidebar-lifecycle", idx),
                    lifecycle_label(lc),
                    count,
                    is_selected,
                    None,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.update_selection_and_notify(cx, move |state| {
                        state.toggle_lifecycle(lc);
                    });
                })),
            );
        }
        section
    }

    fn render_sidebar_labels(&self, cx: &mut Context<Self>) -> Div {
        let labels = self.state.label_counts();
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .pr(px(4.0))
            .child(section_heading("Nhãn"))
            .child(
                div()
                    .id("sidebar-manage-labels-btn")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x27272a))
                    .hover(|style| style.bg(rgb(0x3f3f46)))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0xd4d4d8))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.open_label_manager_modal(window, cx);
                    }))
                    .child("Quản lý"),
            );

        let mut section = div().flex().flex_col().gap(px(4.0)).child(header);

        if labels.is_empty() {
            return section.child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_xs()
                    .text_color(rgb(0x71717a))
                    .child("Chưa có nhãn"),
            );
        }

        for (idx, (label, count)) in labels.into_iter().enumerate() {
            let is_selected = self.state.selected_label_id.as_deref() == Some(label.id.as_str());
            let label_id = label.id.clone();
            let dot_color = label_color_rgb(&label.color);
            section = section.child(
                sidebar_filter_row(
                    ("sidebar-label", idx),
                    label.name.clone(),
                    count,
                    is_selected,
                    Some(dot_color),
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    let target_id = label_id.clone();
                    this.update_selection_and_notify(cx, move |state| {
                        state.toggle_label(target_id);
                    });
                })),
            );
        }
        section
    }

    fn render_inbox(&self, now_ms: i64, cx: &mut Context<Self>) -> Div {
        let mut left_controls = div().flex().items_center().gap(px(6.0));
        if self.state.sidebar_collapsed {
            left_controls = left_controls.child(
                header_button("inbox-expand-sidebar-btn", "»", false).on_click(cx.listener(
                    |this, _event, _window, cx| {
                        this.toggle_sidebar(cx);
                    },
                )),
            );
        }
        left_controls = left_controls
            .child(
                header_button("filter-all-status", "Tất cả", !self.state.only_active).on_click(
                    cx.listener(|this, _event, _window, cx| {
                        if this.state.only_active {
                            this.update_selection_and_notify(cx, |state| {
                                state.toggle_only_active()
                            });
                        }
                    }),
                ),
            )
            .child(
                header_button("filter-running-status", "Đang chạy", self.state.only_active)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if !this.state.only_active {
                            this.update_selection_and_notify(cx, |state| {
                                state.toggle_only_active()
                            });
                        }
                    })),
            );

        let mut right_controls = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if self.state.has_active_filters() {
            right_controls = right_controls.child(
                header_button("clear-filters-btn", "Xóa lọc", false).on_click(cx.listener(
                    |this, _event, _window, cx| {
                        this.update_selection_and_notify(cx, |state| state.clear_filters());
                    },
                )),
            );
        }
        right_controls = right_controls
            .child(
                header_button(
                    "inbox-spotlight-btn",
                    "Tìm ⌘K",
                    self.state.active_modal == ActiveModal::Spotlight,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.open_spotlight_modal(window, cx);
                })),
            )
            .child(
                header_button(
                    "inbox-shortcuts-btn",
                    "?",
                    self.state.active_modal == ActiveModal::Shortcuts,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.toggle_shortcuts_modal(window, cx);
                })),
            )
            .child(
                header_button(
                    "new-session-btn",
                    "+ Mới",
                    self.state.new_session_draft.is_some(),
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.handle_begin_new_session_draft(window, cx);
                })),
            );

        let header = div()
            .min_h(px(52.0))
            .px(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .flex_shrink_0()
            .child(left_controls)
            .child(right_controls);

        let project_subbar = self
            .state
            .selected_project
            .as_deref()
            .map(str::trim)
            .filter(|proj| !proj.is_empty())
            .map(|proj| {
                let proj_key = normalize_project_key(proj);
                let proj_enabled = self
                    .state
                    .auto_approve
                    .projects
                    .iter()
                    .any(|(k, &v)| v && normalize_project_key(k) == proj_key);
                let label = if self.auto_approve_pending {
                    "Đang đổi...".to_string()
                } else {
                    project_auto_approve_label(proj, proj_enabled)
                };
                let target_proj = proj.to_string();
                let pill = auto_approve_pill_base(
                    "inbox-project-auto-approve-toggle",
                    label,
                    self.auto_approve_pending,
                    proj_enabled,
                    false,
                )
                .when(!self.auto_approve_pending, |pill| {
                    pill.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.toggle_auto_approve(
                            AutoApproveScope::Project,
                            Some(target_proj.clone()),
                            !proj_enabled,
                            cx,
                        );
                    }))
                });

                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(rgb(0x27272a))
                    .bg(rgb(0x141417))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .child(format!("Dự án: {proj}")),
                    )
                    .child(pill)
            });

        let body: AnyElement = if self.inbox_rows.is_empty() {
            let hint = if self.state.has_active_filters() {
                "Không có phiên nào khớp bộ lọc hiện tại."
            } else {
                "Chưa có phiên nào được nạp từ workspace."
            };
            div()
                .flex_1()
                .min_h(px(0.0))
                .p(px(10.0))
                .child(empty_state_card(hint))
                .into_any_element()
        } else {
            let view_entity = cx.entity().clone();
            list(self.inbox_list.clone(), move |ix, _window, cx| {
                let view = view_entity.read(cx);
                let Some(row) = view.inbox_rows.get(ix) else {
                    return div().into_any_element();
                };
                match row {
                    InboxRow::SectionHeader {
                        title,
                        count,
                        is_first,
                    } => div()
                        .w_full()
                        .pt(px(if *is_first { 2.0 } else { 10.0 }))
                        .pb(px(6.0))
                        .px(px(4.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0x71717a))
                        .child(*title)
                        .child(count.to_string())
                        .into_any_element(),
                    InboxRow::Session {
                        section_prefix,
                        session_index,
                        is_child,
                        child_count,
                        children_collapsed,
                    } => {
                        let Some(sess) = view.state.snapshot.sessions.get(*session_index) else {
                            return div().into_any_element();
                        };
                        let card = view.render_session_card(
                            section_prefix,
                            ix,
                            sess,
                            *is_child,
                            *child_count,
                            *children_collapsed,
                            now_ms,
                            view_entity.clone(),
                        );
                        if *is_child {
                            div()
                                .w_full()
                                .pb(px(6.0))
                                .pl(px(14.0))
                                .child(
                                    div()
                                        .w_full()
                                        .pl(px(8.0))
                                        .border_l_2()
                                        .border_color(if sess.branch_origin.is_some() {
                                            rgb_alpha(0x06b6d4, 0x66)
                                        } else {
                                            rgb(0x3f3f46)
                                        })
                                        .child(card),
                                )
                                .into_any_element()
                        } else {
                            div().w_full().pb(px(6.0)).child(card).into_any_element()
                        }
                    }
                }
            })
            .flex_1()
            .min_h(px(0.0))
            .size_full()
            .px(px(10.0))
            .py(px(8.0))
            .into_any_element()
        };

        let mut inbox_col = div()
            .w(px(320.0))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(0x111113))
            .border_r_1()
            .border_color(rgb(0x27272a))
            .flex()
            .flex_col()
            .child(header);
        if let Some(subbar) = project_subbar {
            inbox_col = inbox_col.child(subbar);
        }
        inbox_col.child(body)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_session_card(
        &self,
        section_prefix: &'static str,
        idx: usize,
        sess: &Session,
        is_child: bool,
        child_count: usize,
        children_collapsed: bool,
        now_ms: i64,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let is_selected = self.state.new_session_draft.is_none()
            && self.state.selected_session_id.as_deref() == Some(sess.id.as_str());
        let bg = if is_selected {
            rgb(0x1e293b)
        } else {
            rgb(0x18181b)
        };
        let border = if is_selected {
            rgb(0x3b82f6)
        } else {
            rgb(0x27272a)
        };
        let hover_bg = if is_selected {
            rgb(0x1e293b)
        } else {
            rgb(0x27272a)
        };

        let title = if sess.title.trim().is_empty() {
            sess.id.clone()
        } else {
            sess.title.clone()
        };
        let rel_time = format_relative_time(sess.updated_at_ms, now_ms);
        let effective_status = self.state.effective_session_status(sess);
        let waiting_subagents = self.state.effective_waiting_subagents(sess);
        let (status_text, status_color) =
            inbox_status_badge_meta(&effective_status, waiting_subagents);
        let active_subagents_summary = inbox_active_subagents_summary(&sess.subagents);
        let session_id = sess.id.clone();

        let mut top_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if is_selected {
                        rgb(0xffffff)
                    } else {
                        rgb(0xf4f4f5)
                    })
                    .child(title),
            );

        if !is_child && child_count > 0 {
            let collapse_sid = sess.id.clone();
            let collapse_entity = view_entity.clone();
            let collapse_glyph = if children_collapsed { "▸" } else { "▾" };
            top_row = top_row.child(
                div()
                    .id(SharedString::from(format!(
                        "inbox-collapse-{section_prefix}-{idx}-{}",
                        sess.id
                    )))
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x27272a))
                    .hover(|style| style.bg(rgb(0x3f3f46)))
                    .cursor_pointer()
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xd4d4d8))
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let pid = collapse_sid.clone();
                        collapse_entity.update(cx, |this, cx| {
                            this.update_selection_and_notify(cx, move |state| {
                                state.toggle_parent_collapsed(&pid);
                            });
                        });
                    })
                    .child(format!("{collapse_glyph} {child_count}")),
            );
        }

        if sess.pinned_at_ms.is_some() {
            let unpin_sid = sess.id.clone();
            let existing_pin = sess.pinned_at_ms;
            let unpin_entity = view_entity.clone();
            top_row = top_row.child(
                div()
                    .id(SharedString::from(format!(
                        "inbox-unpin-{section_prefix}-{idx}-{}",
                        sess.id
                    )))
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb_alpha(0xf59e0b, 0x55))
                    .bg(rgb_alpha(0xf59e0b, 0x1c))
                    .hover(|style| style.bg(rgb_alpha(0xf59e0b, 0x33)))
                    .cursor_pointer()
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xfcd34d))
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_event, window, cx| {
                        cx.stop_propagation();
                        let sid = unpin_sid.clone();
                        unpin_entity.update(cx, |this, cx| {
                            this.mutate_session_pin(sid, false, existing_pin, false, window, cx);
                        });
                    })
                    .child("★ Ghim"),
            );
        }

        if !rel_time.is_empty() {
            top_row = top_row.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(0x71717a))
                    .child(rel_time),
            );
        }
        {
            let split_sid = sess.id.clone();
            let split_entity = view_entity.clone();
            top_row = top_row.child(
                div()
                    .id(SharedString::from(format!(
                        "inbox-split-{section_prefix}-{idx}-{}",
                        sess.id
                    )))
                    .flex_shrink_0()
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x18181b))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_size(px(10.0))
                    .text_color(rgb(0xa1a1aa))
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let sid = split_sid.clone();
                        split_entity.update(cx, |this, cx| {
                            this.handle_open_session_in_right_split(sid, cx);
                        });
                    })
                    .child("⊞"),
            );
        }

        let mut left_meta = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .flex_1()
            .min_w(px(0.0));
        if is_child {
            let is_branch = sess.branch_origin.is_some();
            left_meta = left_meta.child(
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(if is_branch {
                        rgb_alpha(0x06b6d4, 0x55)
                    } else {
                        rgb(0x3f3f46)
                    })
                    .bg(if is_branch {
                        rgb_alpha(0x06b6d4, 0x1a)
                    } else {
                        rgb(0x27272a)
                    })
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if is_branch {
                        rgb(0x67e8f9)
                    } else {
                        rgb(0xd4d4d8)
                    })
                    .child(if is_branch { "Nhánh" } else { "Con" }),
            );
        }
        let project = sess.project_name.trim();
        if !project.is_empty() {
            left_meta = left_meta.child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child(project.to_string()),
            );
        }
        left_meta = left_meta.child(
            div()
                .flex_shrink_0()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(rgb(0x27272a))
                .text_xs()
                .text_color(rgb(0xd4d4d8))
                .child(sess.agent_type.display_name().to_string()),
        );
        if sess.lifecycle_state != SessionLifecycleState::Active {
            left_meta = left_meta.child(
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x18181b))
                    .text_size(px(10.0))
                    .text_color(rgb(0xa1a1aa))
                    .child(lifecycle_label(sess.lifecycle_state)),
            );
        }

        let meta_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .w_full()
            .child(left_meta)
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(rgb_alpha(status_color, 0x55))
                    .bg(rgb_alpha(status_color, 0x26))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(status_color))
                    .child(status_text),
            );

        let root_group = (!is_child && !sess.group_id.trim().is_empty())
            .then(|| self.groups_by_id.get(sess.group_id.trim()))
            .flatten();

        let mut seen_labels = HashSet::new();
        let matched_labels: Vec<&SessionLabel> = sess
            .label_ids
            .iter()
            .filter(|id| seen_labels.insert(id.as_str()))
            .filter_map(|id| self.labels_by_id.get(id.as_str()))
            .collect();

        let mut card = div()
            .id(SharedString::from(format!(
                "session-{section_prefix}-{idx}-{}",
                sess.id
            )))
            .w_full()
            .p(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(border)
            .bg(bg)
            .when(
                sess.lifecycle_state == SessionLifecycleState::Dropped,
                |el| el.opacity(0.65),
            )
            .hover(move |style| style.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_click(move |_event, _window, cx| {
                let target_id = session_id.clone();
                view_entity.update(cx, |this, cx| {
                    this.update_selection_and_notify(cx, move |state| {
                        state.select_session(target_id);
                    });
                });
            })
            .child(top_row)
            .child(meta_row);

        if let Some((sub_summary, has_waiting_perm)) = active_subagents_summary {
            let dot_color = if has_waiting_perm { 0xf59e0b } else { 0x22c55e };
            let text_color = if has_waiting_perm { 0xfcd34d } else { 0x67e8f9 };
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .min_w(px(0.0))
                    .child(
                        div()
                            .w(px(6.0))
                            .h(px(6.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(rgb(dot_color)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_xs()
                            .text_color(rgb(text_color))
                            .child(sub_summary),
                    ),
            );
        }

        if root_group.is_some() || !matched_labels.is_empty() {
            let mut chips = div().flex().flex_wrap().gap(px(4.0));
            if let Some(grp) = root_group {
                chips = chips.child(render_group_pill(&grp.name));
            }
            for label in matched_labels {
                chips = chips.child(render_label_chip(label));
            }
            card = card.child(chips);
        }

        card
    }

    pub(crate) fn render_chat(&self, now_ms: i64, cx: &mut Context<Self>) -> Div {
        let draft = self.state.new_session_draft.as_ref();
        let active_session = if draft.is_some() {
            None
        } else {
            self.state.active_session()
        };

        let body: AnyElement = if let Some(draft) = draft {
            self.render_draft_empty_state(draft).into_any_element()
        } else if active_session.is_none() {
            let empty_text = if self.state.snapshot.sessions.is_empty() {
                "Không có phiên nào khả dụng trong workspace."
            } else {
                "Chọn một phiên ở danh sách bên trái để xem nội dung hội thoại."
            };
            div()
                .flex_1()
                .min_h(px(0.0))
                .p(px(16.0))
                .child(empty_state_card(empty_text))
                .into_any_element()
        } else if self.state.chat_view_mode == ChatViewMode::Diff {
            self.render_diff_body(cx)
        } else if self.chat_rows.is_empty() {
            let empty_msg = match &self.state.chat_view_mode {
                ChatViewMode::Subagent { subagent_id, .. } => {
                    if self.state.subagent_loading.as_deref() == Some(subagent_id.as_str()) {
                        "Đang tải tiến độ subagent..."
                    } else if self.state.subagent_error.is_some() {
                        "Không thể tải lịch sử subagent."
                    } else {
                        "Subagent này chưa ghi nhận tin nhắn nào."
                    }
                }
                ChatViewMode::Chat
                | ChatViewMode::Diff
                | ChatViewMode::Workflows
                | ChatViewMode::PullRequests
                | ChatViewMode::Extensions => {
                    chat_empty_state_text(self.state.load_error.as_deref())
                }
            };
            div()
                .flex_1()
                .min_h(px(0.0))
                .p(px(16.0))
                .child(empty_state_card(empty_msg))
                .into_any_element()
        } else {
            let view_entity = cx.entity().clone();
            list(self.chat_list.clone(), move |ix, _window, cx| {
                let view = view_entity.read(cx);
                let Some(row) = view.chat_rows.get(ix) else {
                    return div().into_any_element();
                };
                match row {
                    ChatRow::LoadMore { hidden_older } => {
                        let entity = view_entity.clone();
                        div()
                            .w_full()
                            .pb(px(12.0))
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .id("load-more-messages-btn")
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(rgb(0x3f3f46))
                                    .bg(rgb(0x18181b))
                                    .hover(|style| style.bg(rgb(0x27272a)))
                                    .cursor_pointer()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xe4e4e7))
                                    .on_click(move |_event, _window, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.handle_load_more_messages(cx);
                                        });
                                    })
                                    .child(format!("Tải thêm tin nhắn cũ ({hidden_older})")),
                            )
                            .into_any_element()
                    }
                    ChatRow::Message { message_index } => {
                        let msg = match &view.state.chat_view_mode {
                            ChatViewMode::Subagent { subagent_id, .. } => view
                                .state
                                .subagent_messages
                                .get(subagent_id)
                                .and_then(|msgs| msgs.get(*message_index)),
                            ChatViewMode::Chat
                            | ChatViewMode::Diff
                            | ChatViewMode::Workflows
                            | ChatViewMode::PullRequests
                            | ChatViewMode::Extensions => view
                                .state
                                .selected_session_id
                                .as_deref()
                                .and_then(|session_id| {
                                    view.state
                                        .messages_by_session
                                        .get(session_id)
                                        .and_then(|msgs| msgs.get(*message_index))
                                }),
                        };
                        let Some(msg) = msg else {
                            return div().into_any_element();
                        };
                        div()
                            .w_full()
                            .pb(px(12.0))
                            .child(view.render_message_item(ix, msg, now_ms, view_entity.clone()))
                            .into_any_element()
                    }
                    ChatRow::StreamingTurn => {
                        let Some(turn) = view.state.active_streaming_turn() else {
                            return div().into_any_element();
                        };
                        div()
                            .w_full()
                            .pb(px(12.0))
                            .child(view.render_streaming_turn(turn, now_ms, &view_entity))
                            .into_any_element()
                    }
                }
            })
            .flex_1()
            .min_h(px(0.0))
            .size_full()
            .px(px(16.0))
            .py(px(14.0))
            .into_any_element()
        };

        let mut col = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .bg(rgb(0x09090b))
            .flex()
            .flex_col()
            .child(self.render_chat_header(draft, active_session, cx));

        if let Some(banner) = self.render_status_banners(cx) {
            col = col.child(banner);
        }
        if let Some(voice_strip) = self.render_voice_status_strip(false, cx) {
            col = col.child(voice_strip);
        }

        if draft.is_none()
            && self.state.chat_view_mode == ChatViewMode::Chat
            && let Some(origin) = active_session.and_then(|sess| sess.branch_origin.as_ref())
        {
            let source_sid = origin.source_session_id.trim().to_string();
            let source_exists = !source_sid.is_empty()
                && self
                    .state
                    .snapshot
                    .sessions
                    .iter()
                    .any(|sess| sess.id == source_sid);
            let mut branch_banner = div()
                .w_full()
                .flex_shrink_0()
                .px(px(16.0))
                .py(px(7.0))
                .border_b_1()
                .border_color(rgb_alpha(0x06b6d4, 0x40))
                .bg(rgb_alpha(0x06b6d4, 0x12))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_xs()
                        .text_color(rgb(0xa5f3fc))
                        .child(branch_origin_banner_text(origin)),
                );
            if source_exists {
                branch_banner = branch_banner.child(
                    div()
                        .id("chat-branch-source-jump-btn")
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(rgb_alpha(0x06b6d4, 0x66))
                        .bg(rgb_alpha(0x06b6d4, 0x22))
                        .hover(|style| style.bg(rgb_alpha(0x06b6d4, 0x38)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0x67e8f9))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            let target_sid = source_sid.clone();
                            this.update_selection_and_notify(cx, move |state| {
                                state.select_session_from_spotlight(&target_sid);
                            });
                        }))
                        .child("Mở phiên nguồn"),
                );
            }
            col = col.child(branch_banner);
        }

        if draft.is_none()
            && self.state.chat_view_mode == ChatViewMode::Chat
            && let Some(sess) = active_session
            && let Some(wf_strip) = self.render_chat_workflow_strip(&sess.id, cx)
        {
            col = col.child(wf_strip);
        }

        if draft.is_none()
            && self.state.chat_view_mode == ChatViewMode::Chat
            && let Some(sess) = active_session
            && let Some(subagents_card) = self.render_subagents_card(sess, cx)
        {
            col = col.child(subagents_card);
        }

        let mut body_container = div()
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .child(body);
        if draft.is_none()
            && !matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. })
            && let Some(sess) = active_session
            && let Some(popover) = self.render_header_popover(sess, cx)
        {
            body_container = body_container.child(popover);
        }

        col = col.child(body_container);

        if let Some(perms_panel) = self.render_pending_permissions(now_ms, cx) {
            col = col.child(perms_panel);
        }

        if draft.is_none()
            && self.state.chat_view_mode == ChatViewMode::Chat
            && let Some(sess) = active_session
            && let Some(wf_run) = self.state.active_workflow_for_session(&sess.id)
            && wf_run.status == WorkflowRunStatus::WaitingCheckpoint
        {
            col = col.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(16.0))
                    .pt(px(8.0))
                    .pb(px(4.0))
                    .border_t_1()
                    .border_color(rgb(0x27272a))
                    .bg(rgb(0x0b0b0e))
                    .child(self.render_workflow_checkpoint_card(wf_run, true, cx)),
            );
        }

        if matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. }) {
            col.child(self.render_subagent_readonly_footer(cx))
        } else {
            if let Some(queue_strip) = self.render_composer_queue_strip(cx) {
                col = col.child(queue_strip);
            }

            if let Some(picker_popover) = self.render_composer_picker_popover(cx) {
                col = col.child(picker_popover);
            }

            if let Some(popup) = self.render_at_mention_popup(cx) {
                col = col.child(popup);
            }

            if draft.is_none()
                && self.state.composer_eligibility() == ComposerEligibility::DisabledWorkflowLocked
                && let Some(sess) = active_session
                && let Some(lock_notice) = self.render_workflow_locked_notice(&sess.id, cx)
            {
                col = col.child(lock_notice);
            } else if let Some(notice) = self.render_external_running_notice(active_session) {
                col = col.child(notice);
            }

            col.child(self.render_composer_bar(cx)).on_drop(cx.listener(
                |this, paths: &ExternalPaths, _window, cx| {
                    this.handle_external_file_drop(paths.paths(), cx);
                },
            ))
        }
    }

    fn render_subagent_readonly_footer(&self, cx: &mut Context<Self>) -> Div {
        div()
            .w_full()
            .flex_shrink_0()
            .px(px(16.0))
            .py(px(10.0))
            .border_t_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x0d0d10))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .min_w(px(0.0))
                    .child(
                        div()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(rgb(0x06b6d4)),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .child("Đang xem tiến độ Subagent (chỉ đọc)"),
                    ),
            )
            .child(
                div()
                    .id("subagent-footer-back-btn")
                    .flex_shrink_0()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x18181b))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xe4e4e7))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_close_subagent(cx);
                    }))
                    .child("Quay về phiên cha"),
            )
    }

    fn render_subagents_card(
        &self,
        sess: &Session,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if sess.subagents.is_empty() {
            return None;
        }
        let active: Vec<&SubagentInfo> = sess
            .subagents
            .iter()
            .filter(|sub| is_subagent_active(sub))
            .collect();
        let finished: Vec<&SubagentInfo> = sess
            .subagents
            .iter()
            .filter(|sub| !is_subagent_active(sub))
            .collect();

        if active.is_empty() {
            let expanded = self.expanded_idle_subagents_sessions.contains(&sess.id);
            let toggle_sid = sess.id.clone();
            let toggle_glyph = if expanded { "▾" } else { "▸" };
            let mut card = div()
                .id("subagents-card")
                .w_full()
                .flex_shrink_0()
                .px(px(16.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(rgb(0x27272a))
                .bg(rgb(0x0d0d10))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "subagents-idle-toggle-{}",
                            sess.id
                        )))
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(rgb(0x27272a))
                        .bg(rgb(0x141417))
                        .hover(|style| style.bg(rgb(0x1c1c21)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.toggle_idle_subagents_card(&toggle_sid, cx);
                        }))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xd4d4d8))
                                .child(format!(
                                    "Subagents · {} đã xong {toggle_glyph}",
                                    finished.len()
                                )),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x71717a))
                                .child(if expanded { "Thu gọn" } else { "Mở xem" }),
                        ),
                );
            if expanded {
                let mut rows = div()
                    .id("subagents-idle-rows-scroll")
                    .w_full()
                    .max_h(px(200.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(4.0));
                for sub in finished {
                    rows = rows.child(self.render_subagent_row(&sess.id, sub, cx));
                }
                card = card.child(rows);
            }
            return Some(card);
        }

        let has_waiting_perm = active.iter().any(|sub| {
            sub.has_pending_permission || sub.status == SessionStatus::WaitingPermission
        });
        let dot_color = if has_waiting_perm { 0xf59e0b } else { 0x22c55e };
        let heading = if self.state.effective_waiting_subagents(sess) {
            "Đang chờ subagent"
        } else {
            "Subagents đang chạy"
        };
        let finished_expanded = self.expanded_finished_subagents_sessions.contains(&sess.id);

        let mut active_rows = div()
            .id("subagents-active-rows-scroll")
            .w_full()
            .max_h(px(200.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .flex()
            .flex_col()
            .gap(px(4.0));
        for sub in &active {
            active_rows = active_rows.child(self.render_subagent_row(&sess.id, sub, cx));
        }

        let mut card = div()
            .id("subagents-card")
            .w_full()
            .flex_shrink_0()
            .px(px(16.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x0d0d10))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(rgb(dot_color)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xf4f4f5))
                                    .child(heading),
                            ),
                    )
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(rgb_alpha(dot_color, 0x55))
                            .bg(rgb_alpha(dot_color, 0x1c))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(dot_color))
                            .child(format!("{} đang chạy", active.len())),
                    ),
            )
            .child(active_rows);

        if !finished.is_empty() {
            let toggle_sid = sess.id.clone();
            let toggle_glyph = if finished_expanded { "▾" } else { "▸" };
            card = card.child(
                div()
                    .id(SharedString::from(format!(
                        "subagents-finished-toggle-{}",
                        sess.id
                    )))
                    .w_full()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(rgb(0x141417))
                    .hover(|style| style.bg(rgb(0x1c1c21)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.toggle_finished_subagents_fold(&toggle_sid, cx);
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .child(format!("Đã hoàn tất ({}) {toggle_glyph}", finished.len())),
                    ),
            );
            if finished_expanded {
                let mut fin_rows = div()
                    .id("subagents-finished-rows-scroll")
                    .w_full()
                    .max_h(px(160.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(4.0));
                for sub in finished {
                    fin_rows = fin_rows.child(self.render_subagent_row(&sess.id, sub, cx));
                }
                card = card.child(fin_rows);
            }
        }

        Some(card)
    }

    fn render_subagent_row(
        &self,
        parent_id: &str,
        sub: &SubagentInfo,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = is_subagent_active(sub);
        let is_stopping = self.state.subagent_stopping_ids.contains(&sub.id);
        let (status_label, status_color) = subagent_status_badge_meta(sub);
        let dot_color = status_color;
        let detail_raw = if sub.status == SessionStatus::Running && !sub.activity.trim().is_empty()
        {
            sub.activity.trim()
        } else if !sub.summary.trim().is_empty() {
            sub.summary.trim()
        } else {
            sub.activity.trim()
        };
        let detail = truncate_chars(detail_raw, 72);
        let display_name = subagent_display_name(&sub.id, Some(sub));

        let open_pid = parent_id.to_string();
        let open_sid = sub.id.clone();
        let view_pid = parent_id.to_string();
        let view_sid = sub.id.clone();

        let mut left = div().flex_1().min_w(px(0.0)).flex().flex_col().gap(px(2.0));
        let mut title_line = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .min_w(px(0.0))
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xf4f4f5))
                    .child(display_name),
            );
        if !sub.role.trim().is_empty() {
            title_line = title_line.child(
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x27272a))
                    .text_size(px(10.0))
                    .text_color(rgb(0xa1a1aa))
                    .child(sub.role.trim().to_string()),
            );
        }
        left = left.child(title_line);
        if !detail.is_empty() {
            left = left.child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child(detail),
            );
        }

        let mut right = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .flex_shrink_0()
            .child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(rgb_alpha(status_color, 0x55))
                    .bg(rgb_alpha(status_color, 0x20))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(status_color))
                    .child(status_label),
            )
            .child(
                div()
                    .id(SharedString::from(format!("subagent-view-{}", sub.id)))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x18181b))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xe4e4e7))
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        cx.stop_propagation();
                        this.handle_open_subagent_in_split(
                            view_pid.clone(),
                            view_sid.clone(),
                            window,
                            cx,
                        );
                    }))
                    .child("Xem"),
            );

        if active {
            let stop_pid = parent_id.to_string();
            let stop_sid = sub.id.clone();
            let mut stop_btn = div()
                .id(SharedString::from(format!("subagent-stop-{}", sub.id)))
                .px(px(7.0))
                .py(px(2.0))
                .rounded(px(5.0))
                .border_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                });
            if is_stopping {
                stop_btn = stop_btn
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x27272a))
                    .text_color(rgb(0x71717a))
                    .on_click(|_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .child("Đang dừng...");
            } else {
                stop_btn = stop_btn
                    .border_color(rgb(0x991b1b))
                    .bg(rgb(0x7f1d1d))
                    .hover(|style| style.bg(rgb(0x991b1b)))
                    .cursor_pointer()
                    .text_color(rgb(0xfecaca))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.handle_stop_subagent(stop_pid.clone(), stop_sid.clone(), cx);
                    }))
                    .child("■ Dừng");
            }
            right = right.child(stop_btn);
        }

        div()
            .id(SharedString::from(format!("subagent-row-{}", sub.id)))
            .w_full()
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(if active {
                rgb_alpha(status_color, 0x44)
            } else {
                rgb(0x27272a)
            })
            .bg(rgb(0x141417))
            .hover(|style| style.bg(rgb(0x1e1e24)))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.handle_open_subagent_in_split(open_pid.clone(), open_sid.clone(), window, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(rgb(dot_color)),
                    )
                    .child(left),
            )
            .child(right)
    }

    fn render_draft_empty_state(&self, draft: &NewSessionDraft) -> Div {
        let subtitle = new_session_header_subtitle(draft);
        let agent_name = draft.agent_type.display_name();
        let heading = if draft.branch_source.is_some() {
            "Rẽ nhánh hội thoại mới".to_string()
        } else if draft.parent_session_id.is_some() {
            "Phiên con Antigravity mới".to_string()
        } else {
            format!("Phiên {agent_name} mới")
        };
        let status_note = if draft.submitting {
            format!("Đang khởi tạo phiên {agent_name}...")
        } else if draft.agent_type == AgentType::Cline {
            "Nhập prompt bên dưới và nhấn Enter (hoặc Gửi) để bắt đầu phiên Cline mới. Cline chỉ nhận tệp văn bản, không nhận ảnh.".to_string()
        } else if is_app_managed_agent(&draft.agent_type) {
            format!(
                "Nhập prompt bên dưới và nhấn Enter (hoặc Gửi) để bắt đầu phiên {agent_name} mới."
            )
        } else {
            "Nhập prompt bên dưới và nhấn Enter (hoặc Gửi) để bắt đầu phiên Antigravity mới."
                .to_string()
        };
        let mut card = div()
            .w_full()
            .max_w(px(560.0))
            .p(px(20.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x111113))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xf4f4f5))
                    .child(heading),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x93c5fd))
                    .child(format!("Workspace: {subtitle}")),
            );
        if let Some(branch) = draft.branch_source.as_ref() {
            card = card.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(rgb_alpha(0x06b6d4, 0x44))
                    .bg(rgb_alpha(0x06b6d4, 0x14))
                    .text_xs()
                    .text_color(rgb(0xa5f3fc))
                    .child(format!(
                        "Rẽ nhánh từ \"{}\" (bước #{}, {} tin nhắn) — {}",
                        branch.session_title,
                        branch.step_index,
                        branch.snapshot_count,
                        branch.preview_snippet
                    )),
            );
        } else if let Some(parent_title) = draft.parent_session_title.as_deref() {
            card = card.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x18181b))
                    .text_xs()
                    .text_color(rgb(0xd4d4d8))
                    .child(format!("Phiên con của \"{parent_title}\"")),
            );
        } else if let Some(group_name) = draft.group_name.as_deref() {
            card = card.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(rgb_alpha(0x06b6d4, 0x44))
                    .bg(rgb_alpha(0x06b6d4, 0x14))
                    .text_xs()
                    .text_color(rgb(0xa5f3fc))
                    .child(format!("Thuộc nhóm \"{group_name}\"")),
            );
        }
        div()
            .flex_1()
            .min_h(px(0.0))
            .p(px(20.0))
            .flex()
            .flex_col()
            .justify_center()
            .items_center()
            .child(card.child(div().text_sm().text_color(rgb(0xa1a1aa)).child(status_note)))
    }

    fn render_chat_header(
        &self,
        draft: Option<&NewSessionDraft>,
        active_session: Option<&Session>,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut header_left = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.0));

        if let Some(draft) = draft {
            let draft_heading = if draft.branch_source.is_some() {
                "Rẽ nhánh hội thoại mới".to_string()
            } else if draft.parent_session_id.is_some() {
                "Phiên con Antigravity mới".to_string()
            } else {
                format!("Phiên {} mới", draft.agent_type.display_name())
            };
            header_left = header_left
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(draft_heading),
                )
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(0xa1a1aa))
                        .child(new_session_header_subtitle(draft)),
                );
            if draft.branch_source.is_none() && draft.parent_session_id.is_none() {
                let entity = cx.entity().clone();
                let make_btn = |label: &'static str, agent: AgentType, active: bool| {
                    let entity = entity.clone();
                    let element_id = match agent {
                        AgentType::Cline => "new-session-agent-cline",
                        AgentType::Cursor => "new-session-agent-cursor",
                        AgentType::Devin => "new-session-agent-devin",
                        AgentType::OpenCode => "new-session-agent-opencode",
                        AgentType::Codex => "new-session-agent-codex",
                        _ => "new-session-agent-antigravity",
                    };
                    div()
                        .id(element_id)
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(if active { 0x3b82f6 } else { 0x3f3f46 }))
                        .bg(rgb(if active { 0x1e3a8a } else { 0x18181b }))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(rgb(if active { 0xdbeafe } else { 0xd4d4d8 }))
                        .child(label)
                        .on_click(move |_event, _window, cx| {
                            entity.update(cx, |this, cx| {
                                this.handle_set_draft_agent_type(agent.clone(), cx);
                            });
                        })
                };
                header_left = header_left.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .mt(px(2.0))
                        .child(make_btn(
                            "Antigravity",
                            AgentType::Antigravity,
                            draft.agent_type == AgentType::Antigravity,
                        ))
                        .child(make_btn(
                            "Cline",
                            AgentType::Cline,
                            draft.agent_type == AgentType::Cline,
                        ))
                        .child(make_btn(
                            "Grok Build",
                            AgentType::Cursor,
                            draft.agent_type == AgentType::Cursor,
                        ))
                        .child(make_btn(
                            "Devin",
                            AgentType::Devin,
                            draft.agent_type == AgentType::Devin,
                        ))
                        .child(make_btn(
                            "OpenCode",
                            AgentType::OpenCode,
                            draft.agent_type == AgentType::OpenCode,
                        ))
                        .child(make_btn(
                            "Codex",
                            AgentType::Codex,
                            draft.agent_type == AgentType::Codex,
                        )),
                );
            }
        } else if let ChatViewMode::Subagent {
            parent_session_id,
            subagent_id,
        } = &self.state.chat_view_mode
        {
            let parent_opt = self
                .state
                .active_subagent_info()
                .map(|(p, _)| p)
                .or(active_session);
            let sub_info = self
                .state
                .active_subagent_info()
                .and_then(|(_, s)| s)
                .or_else(|| {
                    self.subagent_info_cache
                        .get(subagent_id)
                        .filter(|cached| cached.parent_id == *parent_session_id)
                });
            let sub_name = subagent_display_name(subagent_id, sub_info);
            let sub_role = sub_info
                .map(|s| s.role.trim())
                .filter(|r| !r.is_empty())
                .map(str::to_string);
            let parent_title = parent_opt
                .map(|p| {
                    let t = p.title.trim();
                    if t.is_empty() {
                        p.id.clone()
                    } else {
                        t.to_string()
                    }
                })
                .unwrap_or_else(|| parent_session_id.clone());
            let sub_activity = sub_info
                .map(|s| s.activity.trim())
                .filter(|a| !a.is_empty())
                .map(str::to_string);
            let subtitle = match sub_activity {
                Some(act) => format!("Subagent của \"{parent_title}\" · {act}"),
                None => format!("Subagent của \"{parent_title}\""),
            };

            let mut title_row = div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id("subagent-back-btn")
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(0x3f3f46))
                        .bg(rgb(0x18181b))
                        .hover(|style| style.bg(rgb(0x27272a)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xe4e4e7))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.handle_close_subagent(cx);
                        }))
                        .child("← Phiên cha"),
                )
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(sub_name),
                );
            if let Some(role) = sub_role {
                title_row = title_row.child(
                    div()
                        .flex_shrink_0()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(rgb_alpha(0x06b6d4, 0x55))
                        .bg(rgb_alpha(0x06b6d4, 0x1a))
                        .text_size(px(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0x67e8f9))
                        .child(role),
                );
            }
            header_left = header_left.child(title_row).child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child(subtitle),
            );
        } else if let Some(sess) = active_session {
            let title = if sess.title.trim().is_empty() {
                sess.id.clone()
            } else {
                sess.title.clone()
            };
            let subtitle = {
                let base = session_subtitle(sess);
                let ws = sess.workspace_path.trim();
                if ws.is_empty() {
                    base
                } else {
                    format!("{base} · {ws}")
                }
            };
            let active_rename = self
                .state
                .inline_rename
                .as_ref()
                .filter(|r| r.session_id == sess.id);

            let title_row = if let Some(rename) = active_rename {
                let submitting = rename.submitting || self.state.metadata_pending;
                let mut row = div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.0))
                            .max_w(px(380.0))
                            .child(self.rename_input.clone()),
                    );
                let mut save_btn = div()
                    .id("chat-rename-save-btn")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD);
                if submitting {
                    save_btn = save_btn
                        .bg(rgb(0x27272a))
                        .text_color(rgb(0x71717a))
                        .child("Đang lưu...");
                } else {
                    save_btn = save_btn
                        .bg(rgb(0x2563eb))
                        .hover(|style| style.bg(rgb(0x1d4ed8)))
                        .cursor_pointer()
                        .text_color(rgb(0xffffff))
                        .on_click(cx.listener(|this, _event, window, cx| {
                            let next_title = this.rename_input.read(cx).content().to_string();
                            this.submit_inline_rename(next_title, window, cx);
                        }))
                        .child("Lưu");
                }
                let cancel_btn = div()
                    .id("chat-rename-cancel-btn")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(rgb(0x27272a))
                    .hover(|style| style.bg(rgb(0x3f3f46)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xe4e4e7))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.cancel_inline_rename(window, cx);
                    }))
                    .child("Hủy");
                row = row.child(save_btn).child(cancel_btn);
                row
            } else {
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .id("chat-rename-edit-btn")
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(rgb(0x3f3f46))
                            .bg(rgb(0x18181b))
                            .hover(|style| style.bg(rgb(0x27272a)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(0xd4d4d8))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.start_inline_rename(window, cx);
                            }))
                            .child("Sửa"),
                    )
            };

            header_left = header_left.child(title_row).child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child(subtitle),
            );
        } else {
            header_left = header_left.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xa1a1aa))
                    .child("Chưa chọn phiên"),
            );
        }

        let mut header_right = div().flex().items_center().gap(px(8.0)).flex_shrink_0();
        if let Some(draft) = draft {
            let mut cancel_btn = header_button("cancel-new-session-btn", "Hủy", false);
            if !draft.submitting {
                cancel_btn = cancel_btn.on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_cancel_new_session_draft(cx);
                }));
            }
            header_right = header_right.child(cancel_btn);
        } else if let ChatViewMode::Subagent {
            parent_session_id,
            subagent_id,
        } = &self.state.chat_view_mode
        {
            let sub_info = self
                .state
                .active_subagent_info()
                .and_then(|(_, s)| s)
                .or_else(|| {
                    self.subagent_info_cache
                        .get(subagent_id)
                        .filter(|cached| cached.parent_id == *parent_session_id)
                });
            let has_live_perm = self
                .state
                .pending_permissions
                .values()
                .any(|perm| perm.session_id == *subagent_id);
            let (status_text, status_color) = if has_live_perm {
                ("Cần duyệt", 0xf59e0b)
            } else if let Some(sub) = sub_info {
                subagent_status_badge_meta(sub)
            } else {
                ("Rảnh", 0x71717a)
            };
            let can_stop = has_live_perm || sub_info.is_some_and(is_subagent_active);
            let is_stopping = self.state.subagent_stopping_ids.contains(subagent_id);
            let thinking_label = if self.state.show_all_thinking {
                "Thinking: Hiện"
            } else {
                "Thinking: Ẩn"
            };
            let refresh_pid = parent_session_id.clone();
            let refresh_sid = subagent_id.clone();
            let stop_pid = parent_session_id.clone();
            let stop_sid = subagent_id.clone();

            header_right = header_right
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .border_1()
                        .border_color(rgb_alpha(status_color, 0x55))
                        .bg(rgb_alpha(status_color, 0x26))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(status_color))
                        .child(status_text),
                )
                .child(
                    header_button(
                        "toggle-all-thinking-btn",
                        thinking_label,
                        self.state.show_all_thinking,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_toggle_all_thinking(cx);
                    })),
                )
                .child(
                    header_button("subagent-refresh-btn", "Làm mới", false).on_click(cx.listener(
                        move |this, _event, _window, cx| {
                            this.request_subagent_messages_load(
                                refresh_pid.clone(),
                                refresh_sid.clone(),
                                true,
                                cx,
                            );
                            this.trigger_background_reload(false, cx);
                        },
                    )),
                );

            if can_stop {
                let mut stop_btn = div()
                    .id("subagent-stop-header-btn")
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .border_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .flex_shrink_0();
                if is_stopping {
                    stop_btn = stop_btn
                        .border_color(rgb(0x3f3f46))
                        .bg(rgb(0x27272a))
                        .text_color(rgb(0x71717a))
                        .child("Đang dừng...");
                } else {
                    stop_btn = stop_btn
                        .border_color(rgb(0x991b1b))
                        .bg(rgb(0xdc2626))
                        .hover(|style| style.bg(rgb(0xb91c1c)))
                        .cursor_pointer()
                        .text_color(rgb(0xffffff))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_stop_subagent(stop_pid.clone(), stop_sid.clone(), cx);
                        }))
                        .child("■ Dừng Subagent");
                }
                header_right = header_right.child(stop_btn);
            }
        } else {
            if let Some(sess) = active_session {
                let effective_status = self.state.effective_session_status(sess);
                let (status_text, status_color) = status_badge_meta(&effective_status);
                header_right = header_right
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgb(0x27272a))
                            .text_xs()
                            .text_color(rgb(0xd4d4d8))
                            .child(sess.agent_type.display_name().to_string()),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(rgb_alpha(status_color, 0x55))
                            .bg(rgb_alpha(status_color, 0x26))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(status_color))
                            .child(status_text),
                    );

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
                let inherited_on = !session_direct && auto_source.is_some();
                let aa_label = if self.auto_approve_pending {
                    "Đang đổi..."
                } else {
                    session_auto_approve_badge(session_direct, auto_source)
                };
                let toggle_session_id = sess.id.clone();
                let session_aa_pill = auto_approve_pill_base(
                    "chat-session-auto-approve-toggle",
                    aa_label,
                    self.auto_approve_pending,
                    session_direct,
                    inherited_on,
                )
                .when(!self.auto_approve_pending, |pill| {
                    pill.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.toggle_auto_approve(
                            AutoApproveScope::Session,
                            Some(toggle_session_id.clone()),
                            !session_direct,
                            cx,
                        );
                    }))
                });
                header_right = header_right.child(session_aa_pill);

                if self.state.chat_view_mode == ChatViewMode::Chat {
                    let thinking_label = if self.state.show_all_thinking {
                        "Thinking: Hiện"
                    } else {
                        "Thinking: Ẩn"
                    };
                    header_right = header_right.child(
                        header_button(
                            "toggle-all-thinking-btn",
                            thinking_label,
                            self.state.show_all_thinking,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.handle_toggle_all_thinking(cx);
                            },
                        )),
                    );
                }

                let is_chat_mode = self.state.chat_view_mode == ChatViewMode::Chat;
                let is_diff_mode = self.state.chat_view_mode == ChatViewMode::Diff;
                let diff_count = self.state.active_diff_file_count().filter(|&n| n > 0);

                let chat_tab = div()
                    .id("mode-toggle-chat-btn")
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .bg(if is_chat_mode {
                        rgb(0x2563eb)
                    } else {
                        rgb(0x18181b)
                    })
                    .hover(move |style| {
                        style.bg(if is_chat_mode {
                            rgb(0x1d4ed8)
                        } else {
                            rgb(0x27272a)
                        })
                    })
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if is_chat_mode {
                        rgb(0xffffff)
                    } else {
                        rgb(0xd4d4d8)
                    })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
                    }))
                    .child("Chat");

                let mut diff_tab = div()
                    .id("mode-toggle-diff-btn")
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .bg(if is_diff_mode {
                        rgb(0x2563eb)
                    } else {
                        rgb(0x18181b)
                    })
                    .hover(move |style| {
                        style.bg(if is_diff_mode {
                            rgb(0x1d4ed8)
                        } else {
                            rgb(0x27272a)
                        })
                    })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if is_diff_mode {
                        rgb(0xffffff)
                    } else {
                        rgb(0xd4d4d8)
                    })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_set_chat_view_mode(ChatViewMode::Diff, cx);
                    }))
                    .child("Diff");

                if let Some(count) = diff_count {
                    diff_tab = diff_tab.child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .bg(if is_diff_mode {
                                rgb_alpha(0xffffff, 0x2a)
                            } else {
                                rgb(0x27272a)
                            })
                            .text_xs()
                            .text_color(if is_diff_mode {
                                rgb(0xffffff)
                            } else {
                                rgb(0xe4e4e7)
                            })
                            .child(count.to_string()),
                    );
                }

                let mode_segment = div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .p(px(2.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x18181b))
                    .child(chat_tab)
                    .child(diff_tab);

                header_right = header_right.child(mode_segment);
                if !sess.workspace_path.trim().is_empty() {
                    let ws_for_ed = sess.workspace_path.clone();
                    let ws_for_fd = sess.workspace_path.clone();
                    if !self.state.editors.editors.is_empty() {
                        let default_ed_name =
                            ProjectManagerState::resolve_default_editor(&self.state.editors)
                                .map(|e| e.name.as_str())
                                .unwrap_or("Editor");
                        header_right = header_right.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(2.0))
                                .child(
                                    header_button(
                                        "chat-open-editor-btn",
                                        format!("↗ {default_ed_name}"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _event, _window, cx| {
                                            this.handle_open_project_in_editor(
                                                ws_for_ed.clone(),
                                                None,
                                                cx,
                                            );
                                        },
                                    )),
                                )
                                .when(self.state.editors.editors.len() > 1, |el| {
                                    let picker_open = self.state.active_header_popover
                                        == ActiveHeaderPopover::EditorPicker;
                                    el.child(
                                        header_button(
                                            "chat-open-editor-picker-btn",
                                            "▾",
                                            picker_open,
                                        )
                                        .on_click(
                                            cx.listener(|this, _event, _window, cx| {
                                                this.state.toggle_header_popover(
                                                    ActiveHeaderPopover::EditorPicker,
                                                );
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                }),
                        );
                    }
                    header_right = header_right.child(
                        header_button("chat-open-finder-btn", "Finder", false).on_click(
                            cx.listener(move |this, _event, _window, cx| {
                                this.handle_open_folder(ws_for_fd.clone(), cx);
                            }),
                        ),
                    );
                }
                header_right = header_right.child(self.render_split_header_controls(&sess.id, cx));

                if is_diff_mode {
                    let refresh_session_id = sess.id.clone();
                    header_right = header_right.child(
                        header_button("diff-refresh-btn", "Làm mới", false).on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.request_diff_summary_load(
                                    refresh_session_id.clone(),
                                    true,
                                    cx,
                                );
                            },
                        )),
                    );
                }
            } else {
                let thinking_label = if self.state.show_all_thinking {
                    "Thinking: Hiện"
                } else {
                    "Thinking: Ẩn"
                };
                header_right = header_right.child(
                    header_button(
                        "toggle-all-thinking-btn",
                        thinking_label,
                        self.state.show_all_thinking,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_toggle_all_thinking(cx);
                    })),
                );
            }
        }

        let top_bar = div()
            .min_h(px(52.0))
            .px(px(16.0))
            .py(px(8.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(header_left)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .child(self.render_voice_header_controls("chat-header", cx))
                    .child(header_right),
            );

        let mut header_wrap = div()
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .flex_col()
            .child(top_bar);

        if draft.is_none()
            && !matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. })
            && let Some(sess) = active_session
        {
            let is_pinned = sess.pinned_at_ms.is_some();
            let pin_sid = sess.id.clone();
            let existing_pin = sess.pinned_at_ms;
            let pin_btn = div()
                .id("chat-header-pin-btn")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(999.0))
                .border_1()
                .border_color(if is_pinned {
                    rgb_alpha(0xf59e0b, 0x66)
                } else {
                    rgb(0x3f3f46)
                })
                .bg(if is_pinned {
                    rgb_alpha(0xf59e0b, 0x22)
                } else {
                    rgb(0x18181b)
                })
                .hover(move |style| {
                    style.bg(if is_pinned {
                        rgb_alpha(0xf59e0b, 0x33)
                    } else {
                        rgb(0x27272a)
                    })
                })
                .cursor_pointer()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_pinned {
                    rgb(0xfcd34d)
                } else {
                    rgb(0xd4d4d8)
                })
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.mutate_session_pin(
                        pin_sid.clone(),
                        !is_pinned,
                        existing_pin,
                        false,
                        window,
                        cx,
                    );
                }))
                .child(if is_pinned { "Bỏ ghim" } else { "Ghim" });

            let lifecycle_open = self.state.active_header_popover == ActiveHeaderPopover::Lifecycle;
            let lifecycle_btn = div()
                .id("chat-header-lifecycle-btn")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(999.0))
                .border_1()
                .border_color(if lifecycle_open {
                    rgb(0x3b82f6)
                } else {
                    rgb(0x3f3f46)
                })
                .bg(if lifecycle_open {
                    rgb_alpha(0x2563eb, 0x33)
                } else {
                    rgb(0x18181b)
                })
                .hover(move |style| {
                    style.bg(if lifecycle_open {
                        rgb_alpha(0x2563eb, 0x44)
                    } else {
                        rgb(0x27272a)
                    })
                })
                .cursor_pointer()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if lifecycle_open {
                    rgb(0xbfdbfe)
                } else {
                    rgb(0xd4d4d8)
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state
                        .toggle_header_popover(ActiveHeaderPopover::Lifecycle);
                    cx.notify();
                }))
                .child(format!("{} ▾", lifecycle_label(sess.lifecycle_state)));

            let labels_open = self.state.active_header_popover == ActiveHeaderPopover::Labels;
            let mut seen_labels = HashSet::new();
            let assigned_labels: Vec<&SessionLabel> = sess
                .label_ids
                .iter()
                .filter(|id| seen_labels.insert(id.as_str()))
                .filter_map(|id| self.labels_by_id.get(id.as_str()))
                .collect();
            let labels_btn_text = if assigned_labels.is_empty() {
                "Nhãn ▾".to_string()
            } else {
                format!("Nhãn ({}) ▾", assigned_labels.len())
            };
            let labels_btn = div()
                .id("chat-header-labels-btn")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(999.0))
                .border_1()
                .border_color(if labels_open {
                    rgb(0x3b82f6)
                } else {
                    rgb(0x3f3f46)
                })
                .bg(if labels_open {
                    rgb_alpha(0x2563eb, 0x33)
                } else {
                    rgb(0x18181b)
                })
                .hover(move |style| {
                    style.bg(if labels_open {
                        rgb_alpha(0x2563eb, 0x44)
                    } else {
                        rgb(0x27272a)
                    })
                })
                .cursor_pointer()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if labels_open {
                    rgb(0xbfdbfe)
                } else {
                    rgb(0xd4d4d8)
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state
                        .toggle_header_popover(ActiveHeaderPopover::Labels);
                    cx.notify();
                }))
                .child(labels_btn_text);

            let is_child = !sess.parent_session_id.trim().is_empty();
            let mut left_meta = div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(pin_btn)
                .child(lifecycle_btn)
                .child(labels_btn);

            if !is_child {
                let group_open = self.state.active_header_popover == ActiveHeaderPopover::Group;
                let assigned_group = (!sess.group_id.trim().is_empty())
                    .then(|| self.groups_by_id.get(sess.group_id.trim()))
                    .flatten();
                let group_btn_text = match assigned_group {
                    Some(grp) => format!("Nhóm: {} ▾", truncate_chars(&grp.name, 20)),
                    None => "Nhóm ▾".to_string(),
                };
                let group_btn = div()
                    .id("chat-header-group-btn")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(if group_open {
                        rgb(0x06b6d4)
                    } else if assigned_group.is_some() {
                        rgb_alpha(0x06b6d4, 0x66)
                    } else {
                        rgb(0x3f3f46)
                    })
                    .bg(if group_open {
                        rgb_alpha(0x06b6d4, 0x2e)
                    } else if assigned_group.is_some() {
                        rgb_alpha(0x06b6d4, 0x1a)
                    } else {
                        rgb(0x18181b)
                    })
                    .hover(move |style| {
                        style.bg(if group_open {
                            rgb_alpha(0x06b6d4, 0x3e)
                        } else {
                            rgb(0x27272a)
                        })
                    })
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if group_open || assigned_group.is_some() {
                        rgb(0x67e8f9)
                    } else {
                        rgb(0xd4d4d8)
                    })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.toggle_header_popover(ActiveHeaderPopover::Group);
                        cx.notify();
                    }))
                    .child(group_btn_text);
                left_meta = left_meta.child(group_btn);
            }

            let can_create_sub = sess.agent_type == AgentType::Antigravity
                && (!sess.workspace_path.trim().is_empty()
                    || resolve_root_session_id(&self.state.snapshot.sessions, &sess.id)
                        .and_then(|rid| {
                            self.state
                                .snapshot
                                .sessions
                                .iter()
                                .find(|candidate| candidate.id == rid)
                        })
                        .is_some_and(|root| !root.workspace_path.trim().is_empty()));
            if can_create_sub {
                let sub_sid = sess.id.clone();
                left_meta = left_meta.child(
                    div()
                        .id("chat-header-sub-session-btn")
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(999.0))
                        .border_1()
                        .border_color(rgb(0x3f3f46))
                        .bg(rgb(0x18181b))
                        .hover(|style| style.bg(rgb(0x27272a)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xd4d4d8))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.handle_begin_sub_session_draft(sub_sid.clone(), window, cx);
                        }))
                        .child("Phiên con"),
                );
            }

            if is_child {
                let parent_id = sess.parent_session_id.trim().to_string();
                let parent_title = self
                    .state
                    .snapshot
                    .sessions
                    .iter()
                    .find(|candidate| candidate.id == parent_id)
                    .map(|p| {
                        if p.title.trim().is_empty() {
                            p.id.clone()
                        } else {
                            p.title.clone()
                        }
                    })
                    .unwrap_or_else(|| parent_id.clone());
                let jump_pid = parent_id.clone();
                let detach_cid = sess.id.clone();
                left_meta = left_meta
                    .child(
                        div()
                            .id("chat-header-parent-jump-btn")
                            .flex_shrink_0()
                            .max_w(px(220.0))
                            .truncate()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(rgb_alpha(0x3b82f6, 0x55))
                            .bg(rgb_alpha(0x2563eb, 0x20))
                            .hover(|style| style.bg(rgb_alpha(0x2563eb, 0x33)))
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x93c5fd))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                let target_pid = jump_pid.clone();
                                this.update_selection_and_notify(cx, move |state| {
                                    state.select_session_from_spotlight(&target_pid);
                                });
                            }))
                            .child(format!("Cha: {}", truncate_chars(&parent_title, 20))),
                    )
                    .child(
                        div()
                            .id("chat-header-detach-parent-btn")
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(rgb(0x3f3f46))
                            .bg(rgb(0x18181b))
                            .hover(|style| style.bg(rgb(0x27272a)))
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xd4d4d8))
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.mutate_session_parent(
                                    detach_cid.clone(),
                                    None,
                                    false,
                                    window,
                                    cx,
                                );
                            }))
                            .child("Tách cha"),
                    );
            } else if self.state.can_attach_parent(&sess.id) {
                let attach_sid = sess.id.clone();
                left_meta = left_meta.child(
                    div()
                        .id("chat-header-attach-parent-btn")
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(999.0))
                        .border_1()
                        .border_color(rgb(0x3f3f46))
                        .bg(rgb(0x18181b))
                        .hover(|style| style.bg(rgb(0x27272a)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xd4d4d8))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.open_attach_parent_modal(attach_sid.clone(), window, cx);
                        }))
                        .child("Gắn cha"),
                );
            } else {
                let child_count = self.state.child_sessions_of(&sess.id).len();
                if child_count > 0 {
                    left_meta = left_meta.child(
                        div()
                            .flex_shrink_0()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(rgb(0x27272a))
                            .bg(rgb(0x18181b))
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .child(format!("{child_count} phiên con")),
                    );
                }
            }

            for label in assigned_labels {
                left_meta = left_meta.child(render_label_chip(label));
            }

            let move_sid = sess.id.clone();
            let delete_sid = sess.id.clone();
            let right_meta = div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .flex_shrink_0()
                .child(
                    div()
                        .id("chat-header-move-project-btn")
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(0x3f3f46))
                        .bg(rgb(0x18181b))
                        .hover(|style| style.bg(rgb(0x27272a)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xd4d4d8))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.open_move_project_modal(move_sid.clone(), window, cx);
                        }))
                        .child("Đổi dự án"),
                )
                .child(
                    div()
                        .id("chat-header-delete-session-btn")
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(0x7f1d1d))
                        .bg(rgb(0x2a1215))
                        .hover(|style| style.bg(rgb(0x450a0a)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xfca5a5))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.open_delete_session_modal(delete_sid.clone(), window, cx);
                        }))
                        .child("Xóa"),
                );

            header_wrap = header_wrap.child(
                div()
                    .w_full()
                    .px(px(16.0))
                    .py(px(6.0))
                    .border_t_1()
                    .border_color(rgb(0x1f1f23))
                    .bg(rgb(0x0d0d10))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(left_meta)
                    .child(right_meta),
            );
        }

        header_wrap
    }

    fn render_header_popover(
        &self,
        sess: &Session,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let card: Div = match self.state.active_header_popover {
            ActiveHeaderPopover::None => return None,
            ActiveHeaderPopover::EditorPicker => {
                let ws_path = sess.workspace_path.clone();
                let mut col = div().flex().flex_col().gap(px(4.0));
                for ed in &self.state.editors.editors {
                    let ed_id = ed.id.clone();
                    let ws_open = ws_path.clone();
                    let is_def = self.state.editors.default_editor == ed.id;
                    col = col.child(
                        div()
                            .id(SharedString::from(format!("hdr-ed-opt-{}", ed.id)))
                            .w_full()
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .bg(if is_def {
                                rgb_alpha(0x2563eb, 0x33)
                            } else {
                                rgb(0x18181b)
                            })
                            .hover(|s| s.bg(rgb(0x27272a)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(0xf4f4f5))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.state.close_header_popover();
                                this.handle_open_project_in_editor(
                                    ws_open.clone(),
                                    Some(ed_id.clone()),
                                    cx,
                                );
                            }))
                            .child(if is_def {
                                format!("{} (mặc định)", ed.name)
                            } else {
                                ed.name.clone()
                            }),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xe4e4e7))
                            .child("Mở bằng editor"),
                    )
                    .child(col)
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

                let none_selected = current_gid.is_empty();
                let clear_sid = sess.id.clone();
                list_box = list_box.child(
                    div()
                        .id("header-group-none-opt")
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(if none_selected {
                            rgb_alpha(0x3b82f6, 0x80)
                        } else {
                            rgb(0x18181b)
                        })
                        .bg(if none_selected {
                            rgb_alpha(0x2563eb, 0x33)
                        } else {
                            rgb(0x18181b)
                        })
                        .hover(move |style| {
                            style.bg(if none_selected {
                                rgb_alpha(0x2563eb, 0x44)
                            } else {
                                rgb(0x27272a)
                            })
                        })
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .text_xs()
                        .text_color(if none_selected {
                            rgb(0xffffff)
                        } else {
                            rgb(0xe4e4e7)
                        })
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            if none_selected {
                                this.state.close_header_popover();
                                cx.notify();
                            } else {
                                this.mutate_session_group(clear_sid.clone(), None, window, cx);
                            }
                        }))
                        .child("Không thuộc nhóm")
                        .when(none_selected, |el| {
                            el.child(div().text_color(rgb(0x93c5fd)).child("✓"))
                        }),
                );

                if project_groups.is_empty() {
                    list_box = list_box.child(
                        div()
                            .px(px(8.0))
                            .py(px(6.0))
                            .text_xs()
                            .text_color(rgb(0x71717a))
                            .child("Dự án này chưa có nhóm nào."),
                    );
                } else {
                    for (idx, grp) in project_groups.into_iter().enumerate() {
                        let is_assigned = current_gid == grp.id.as_str();
                        let sid = sess.id.clone();
                        let gid = grp.id.clone();

                        list_box = list_box.child(
                            div()
                                .id(("header-group-opt", idx))
                                .w_full()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(if is_assigned {
                                    rgb_alpha(0x06b6d4, 0x80)
                                } else {
                                    rgb(0x18181b)
                                })
                                .bg(if is_assigned {
                                    rgb_alpha(0x06b6d4, 0x24)
                                } else {
                                    rgb(0x18181b)
                                })
                                .hover(move |style| {
                                    style.bg(if is_assigned {
                                        rgb_alpha(0x06b6d4, 0x33)
                                    } else {
                                        rgb(0x27272a)
                                    })
                                })
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .on_click(cx.listener(move |this, _event, window, cx| {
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
                                                .bg(rgb(0x06b6d4)),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .text_color(rgb(0xe4e4e7))
                                                .child(grp.name.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if is_assigned {
                                            rgb(0x67e8f9)
                                        } else {
                                            rgb(0x52525b)
                                        })
                                        .child(if is_assigned { "✓" } else { " " }),
                                ),
                        );
                    }
                }

                let mut card = div()
                    .w(px(270.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x111113))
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
                                    .text_color(rgb(0xe4e4e7))
                                    .child("Nhóm phiên"),
                            )
                            .child(
                                div()
                                    .id("header-group-close-btn")
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .hover(|style| style.bg(rgb(0x27272a)))
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(rgb(0xa1a1aa))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.state.close_header_popover();
                                        cx.notify();
                                    }))
                                    .child("✕"),
                            ),
                    );

                if let Some(err) = self.state.metadata_error.as_deref() {
                    card = card.child(metadata_error_banner(err));
                }

                card = card.child(list_box);
                if let Some(pid) = resolved_project_id {
                    card = card.child(
                        div()
                            .id("header-group-manage-btn")
                            .pt(px(6.0))
                            .border_t_1()
                            .border_color(rgb(0x27272a))
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .bg(rgb(0x18181b))
                            .hover(|style| style.bg(rgb(0x27272a)))
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x67e8f9))
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.open_group_manager_modal(pid.clone(), window, cx);
                            }))
                            .child("Quản lý nhóm..."),
                    );
                }
                card
            }
            ActiveHeaderPopover::Lifecycle => {
                let options = [
                    SessionLifecycleState::Active,
                    SessionLifecycleState::OnHold,
                    SessionLifecycleState::Complete,
                    SessionLifecycleState::Dropped,
                ];
                let mut list_col = div().flex().flex_col().gap(px(4.0));
                for (idx, lc) in options.into_iter().enumerate() {
                    let raw_val = lifecycle_api_value(lc);
                    let title = lifecycle_label(lc);
                    let is_current = sess.lifecycle_state == lc;
                    let sid = sess.id.clone();
                    list_col = list_col.child(
                        div()
                            .id(("header-lifecycle-opt", idx))
                            .w_full()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(if is_current {
                                rgb_alpha(0x3b82f6, 0x80)
                            } else {
                                rgb(0x18181b)
                            })
                            .bg(if is_current {
                                rgb_alpha(0x2563eb, 0x33)
                            } else {
                                rgb(0x18181b)
                            })
                            .hover(move |style| {
                                style.bg(if is_current {
                                    rgb_alpha(0x2563eb, 0x44)
                                } else {
                                    rgb(0x27272a)
                                })
                            })
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .text_xs()
                            .text_color(if is_current {
                                rgb(0xffffff)
                            } else {
                                rgb(0xe4e4e7)
                            })
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.mutate_session_lifecycle(sid.clone(), raw_val, window, cx);
                            }))
                            .child(title)
                            .when(is_current, |el| {
                                el.child(div().text_color(rgb(0x93c5fd)).child("✓"))
                            }),
                    );
                }

                let reset_sid = sess.id.clone();
                list_col = list_col.child(
                    div()
                        .id("header-lifecycle-reset-btn")
                        .mt(px(4.0))
                        .pt(px(6.0))
                        .border_t_1()
                        .border_color(rgb(0x27272a))
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(rgb(0x18181b))
                        .hover(|style| style.bg(rgb(0x27272a)))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(0xa1a1aa))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.mutate_session_lifecycle(reset_sid.clone(), "", window, cx);
                        }))
                        .child("Đặt mặc định (Đang làm)"),
                );

                div()
                    .w(px(230.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x111113))
                    .p(px(10.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xe4e4e7))
                                    .child("Trạng thái vòng đời"),
                            )
                            .child(
                                div()
                                    .id("header-lifecycle-close-btn")
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .hover(|style| style.bg(rgb(0x27272a)))
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(rgb(0xa1a1aa))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.state.close_header_popover();
                                        cx.notify();
                                    }))
                                    .child("✕"),
                            ),
                    )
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

                if self.state.snapshot.labels.is_empty() {
                    list_box = list_box.child(
                        div()
                            .px(px(8.0))
                            .py(px(6.0))
                            .text_xs()
                            .text_color(rgb(0x71717a))
                            .child("Chưa có nhãn nào."),
                    );
                } else {
                    for (idx, label) in self.state.snapshot.labels.iter().enumerate() {
                        let is_assigned = assigned.contains(label.id.as_str());
                        let dot_color = label_color_rgb(&label.color);
                        let sid = sess.id.clone();
                        let lid = label.id.clone();

                        list_box = list_box.child(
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
                                    rgb(0x18181b)
                                })
                                .bg(if is_assigned {
                                    rgb_alpha(dot_color, 0x22)
                                } else {
                                    rgb(0x18181b)
                                })
                                .hover(move |style| {
                                    style.bg(if is_assigned {
                                        rgb_alpha(dot_color, 0x33)
                                    } else {
                                        rgb(0x27272a)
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
                                                .text_color(rgb(0xe4e4e7))
                                                .child(label.name.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if is_assigned {
                                            rgb(0x93c5fd)
                                        } else {
                                            rgb(0x52525b)
                                        })
                                        .child(if is_assigned { "✓" } else { " " }),
                                ),
                        );
                    }
                }

                let mut card = div()
                    .w(px(270.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x111113))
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
                                    .text_color(rgb(0xe4e4e7))
                                    .child(format!(
                                        "Nhãn phiên ({}/{MAX_LABELS_PER_SESSION})",
                                        assigned.len()
                                    )),
                            )
                            .child(
                                div()
                                    .id("header-labels-close-btn")
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .hover(|style| style.bg(rgb(0x27272a)))
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(rgb(0xa1a1aa))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.state.close_header_popover();
                                        this.state.metadata_error = None;
                                        cx.notify();
                                    }))
                                    .child("✕"),
                            ),
                    );

                if let Some(err) = self.state.metadata_error.as_deref() {
                    card = card.child(metadata_error_banner(err));
                }

                card.child(list_box).child(
                    div()
                        .id("header-labels-manage-btn")
                        .pt(px(6.0))
                        .border_t_1()
                        .border_color(rgb(0x27272a))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(rgb(0x18181b))
                        .hover(|style| style.bg(rgb(0x27272a)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0x93c5fd))
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.open_label_manager_modal(window, cx);
                        }))
                        .child("Quản lý nhãn..."),
                )
            }
        };

        Some(
            div()
                .id("header-popover-backdrop")
                .absolute()
                .inset_0()
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.close_header_popover();
                    this.state.metadata_error = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("header-popover-card")
                        .absolute()
                        .top(px(6.0))
                        .left(px(16.0))
                        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .child(card),
                ),
        )
    }

    fn render_diff_body(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.diff_rows.is_empty() {
            return div()
                .flex_1()
                .min_h(px(0.0))
                .p(px(16.0))
                .child(empty_state_card("Đang chuẩn bị dữ liệu Git diff..."))
                .into_any_element();
        }

        let view_entity = cx.entity().clone();
        list(self.diff_list.clone(), move |ix, _window, cx| {
            let view = view_entity.read(cx);
            let Some(row) = view.diff_rows.get(ix) else {
                return div().into_any_element();
            };
            match row {
                DiffRow::SummaryBar => view.render_diff_summary_bar().into_any_element(),
                DiffRow::InlineError(err) => view
                    .render_diff_inline_error(ix, err, view_entity.clone())
                    .into_any_element(),
                DiffRow::TruncatedSummary { shown, total } => view
                    .render_diff_truncated_summary(*shown, *total)
                    .into_any_element(),
                DiffRow::FilterBar {
                    task_count,
                    all_count,
                    active_filter,
                } => view
                    .render_diff_filter_bar(
                        *task_count,
                        *all_count,
                        *active_filter,
                        view_entity.clone(),
                    )
                    .into_any_element(),
                DiffRow::EmptyState(msg) => view.render_diff_empty_state(msg).into_any_element(),
                DiffRow::FileHeader { path } => view
                    .render_diff_file_header(ix, path, view_entity.clone())
                    .into_any_element(),
                DiffRow::FileStatus {
                    path,
                    message,
                    is_error,
                } => {
                    let is_last = view.is_last_row_for_diff_file(ix, path);
                    view.render_diff_file_status(
                        ix,
                        path,
                        message,
                        *is_error,
                        is_last,
                        view_entity.clone(),
                    )
                    .into_any_element()
                }
                DiffRow::HunkHeader { path, header } => {
                    let is_last = view.is_last_row_for_diff_file(ix, path);
                    view.render_diff_hunk_header(header, is_last)
                        .into_any_element()
                }
                DiffRow::DiffLine {
                    path,
                    hunk_idx,
                    line_idx,
                } => {
                    let is_last = view.is_last_row_for_diff_file(ix, path);
                    view.render_diff_line(path, *hunk_idx, *line_idx, is_last, view_entity.clone())
                        .into_any_element()
                }
                DiffRow::FileTruncated { path } => {
                    let is_last = view.is_last_row_for_diff_file(ix, path);
                    view.render_diff_file_truncated(is_last).into_any_element()
                }
            }
        })
        .flex_1()
        .min_h(px(0.0))
        .size_full()
        .px(px(16.0))
        .py(px(12.0))
        .into_any_element()
    }

    fn is_last_row_for_diff_file(&self, ix: usize, path: &str) -> bool {
        match self.diff_rows.get(ix.saturating_add(1)) {
            Some(
                DiffRow::FileStatus { path: next, .. }
                | DiffRow::HunkHeader { path: next, .. }
                | DiffRow::DiffLine { path: next, .. }
                | DiffRow::FileTruncated { path: next },
            ) => next != path,
            _ => true,
        }
    }

    fn render_diff_summary_bar(&self) -> Div {
        let Some(diff) = self.state.active_diff_state() else {
            return div();
        };
        let Some(summary) = &diff.summary else {
            return div();
        };

        let branch_name = if summary.branch.trim().is_empty() {
            "HEAD"
        } else {
            summary.branch.as_str()
        };

        let mut left = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(8.0))
            .min_w(px(0.0))
            .child(
                div()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x18181b))
                    .font_family("Menlo")
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xe4e4e7))
                    .child(branch_name.to_string()),
            );

        if summary.source == DiffSource::Committed {
            left = left.child(
                div()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(rgb_alpha(0x3b82f6, 0x66))
                    .bg(rgb_alpha(0x3b82f6, 0x22))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x93c5fd))
                    .child("Committed"),
            );
        }

        left = left
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child(format!("{} tệp", summary.total_files)),
            )
            .child(
                div()
                    .font_family("Menlo")
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x4ade80))
                    .child(format!("+{}", summary.total_additions)),
            )
            .child(
                div()
                    .font_family("Menlo")
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xf87171))
                    .child(format!("-{}", summary.total_deletions)),
            );

        let mut bar = div()
            .w_full()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x111113))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(left);

        if diff.loading {
            bar = bar.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(0x93c5fd))
                    .child("Đang làm mới..."),
            );
        }

        div().w_full().pb(px(8.0)).child(bar)
    }

    fn render_diff_inline_error(&self, ix: usize, err: &str, view_entity: Entity<Self>) -> Div {
        let active_id = self.state.selected_session_id.clone();
        let retry_btn = div()
            .id(SharedString::from(format!("diff-inline-retry-{ix}")))
            .flex_shrink_0()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(0x991b1b))
            .bg(rgb(0x450a0a))
            .hover(|style| style.bg(rgb(0x7f1d1d)))
            .cursor_pointer()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(0xfecaca))
            .on_click(move |_event, _window, cx| {
                if let Some(session_id) = active_id.clone() {
                    view_entity.update(cx, |this, cx| {
                        this.request_diff_summary_load(session_id, true, cx);
                    });
                }
            })
            .child("Thử lại");

        div().w_full().pb(px(8.0)).child(
            div()
                .w_full()
                .min_w(px(0.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(rgb(0x7f1d1d))
                .bg(rgb(0x2a1215))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_xs()
                        .text_color(rgb(0xfca5a5))
                        .child(err.to_string()),
                )
                .child(retry_btn),
        )
    }

    fn render_diff_truncated_summary(&self, shown: usize, total: usize) -> Div {
        div().w_full().pb(px(8.0)).child(
            div()
                .w_full()
                .min_w(px(0.0))
                .px(px(12.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(rgb(0x78350f))
                .bg(rgb(0x271c0c))
                .text_xs()
                .text_color(rgb(0xfcd34d))
                .child(format!(
                    "Hiển thị {shown} / {total} tệp thay đổi (đã giới hạn để giữ mượt)."
                )),
        )
    }

    fn render_diff_filter_bar(
        &self,
        task_count: usize,
        all_count: usize,
        active_filter: DiffFilter,
        view_entity: Entity<Self>,
    ) -> Div {
        let task_active = active_filter == DiffFilter::Task;
        let all_active = active_filter == DiffFilter::All;

        let entity_task = view_entity.clone();
        let task_chip = div()
            .id("diff-filter-task-btn")
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(999.0))
            .border_1()
            .border_color(if task_active {
                rgb(0x3b82f6)
            } else {
                rgb(0x3f3f46)
            })
            .bg(if task_active {
                rgb_alpha(0x2563eb, 0x33)
            } else {
                rgb(0x18181b)
            })
            .hover(move |style| {
                style.bg(if task_active {
                    rgb_alpha(0x2563eb, 0x44)
                } else {
                    rgb(0x27272a)
                })
            })
            .cursor_pointer()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(if task_active {
                rgb(0xbfdbfe)
            } else {
                rgb(0xd4d4d8)
            })
            .on_click(move |_event, _window, cx| {
                entity_task.update(cx, |this, cx| {
                    this.handle_set_diff_filter(DiffFilter::Task, cx);
                });
            })
            .child(format!("Phiên này ({task_count})"));

        let all_chip = div()
            .id("diff-filter-all-btn")
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(999.0))
            .border_1()
            .border_color(if all_active {
                rgb(0x3b82f6)
            } else {
                rgb(0x3f3f46)
            })
            .bg(if all_active {
                rgb_alpha(0x2563eb, 0x33)
            } else {
                rgb(0x18181b)
            })
            .hover(move |style| {
                style.bg(if all_active {
                    rgb_alpha(0x2563eb, 0x44)
                } else {
                    rgb(0x27272a)
                })
            })
            .cursor_pointer()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(if all_active {
                rgb(0xbfdbfe)
            } else {
                rgb(0xd4d4d8)
            })
            .on_click(move |_event, _window, cx| {
                view_entity.update(cx, |this, cx| {
                    this.handle_set_diff_filter(DiffFilter::All, cx);
                });
            })
            .child(format!("Toàn repo ({all_count})"));

        div()
            .w_full()
            .pb(px(4.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(task_chip)
            .child(all_chip)
    }

    fn render_diff_empty_state(&self, msg: &'static str) -> Div {
        div()
            .w_full()
            .py(px(28.0))
            .px(px(16.0))
            .flex()
            .justify_center()
            .items_center()
            .child(div().text_sm().text_color(rgb(0xa1a1aa)).child(msg))
    }

    fn render_diff_file_header(&self, ix: usize, path: &str, view_entity: Entity<Self>) -> Div {
        let Some(diff) = self.state.active_diff_state() else {
            return div();
        };
        let Some(summary) = &diff.summary else {
            return div();
        };
        let Some(file) = summary.files.iter().find(|item| item.path == path) else {
            return div();
        };

        let expanded = diff.expanded_files.contains(path);
        let (status_code, status_color) = diff_status_badge_meta(&file.status);
        let (dir_prefix, file_name) = split_diff_path(&file.path);
        let show_task_chip = summary.has_task_filter
            && WorkspaceState::effective_diff_filter(summary, diff.filter) == DiffFilter::All
            && file.touched_by_task;

        let mut path_row = div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_x_hidden()
            .flex()
            .items_center()
            .gap(px(0.0))
            .font_family("Menlo")
            .text_xs();

        if file.status == DiffFileStatus::Renamed && !file.old_path.is_empty() {
            path_row = path_row.child(
                div()
                    .text_color(rgb(0x71717a))
                    .child(format!("{} -> ", file.old_path)),
            );
        }
        if !dir_prefix.is_empty() {
            path_row = path_row.child(
                div()
                    .text_color(rgb(0xa1a1aa))
                    .child(dir_prefix.to_string()),
            );
        }
        path_row = path_row.child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xf4f4f5))
                .child(file_name.to_string()),
        );

        let mut left = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(20.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb_alpha(status_color, 0x66))
                    .bg(rgb_alpha(status_color, 0x22))
                    .flex()
                    .justify_center()
                    .font_family("Menlo")
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(status_color))
                    .child(status_code),
            )
            .child(path_row);

        if show_task_chip {
            left = left.child(
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(rgb_alpha(0x3b82f6, 0x55))
                    .bg(rgb_alpha(0x3b82f6, 0x22))
                    .text_xs()
                    .text_color(rgb(0x93c5fd))
                    .child("Phiên này"),
            );
        }

        let mut right = div().flex().items_center().gap(px(8.0)).flex_shrink_0();
        if file.is_binary {
            right = right.child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x27272a))
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child("Binary"),
            );
        } else {
            right = right
                .child(
                    div()
                        .font_family("Menlo")
                        .text_xs()
                        .text_color(rgb(0x4ade80))
                        .child(format!("+{}", file.additions)),
                )
                .child(
                    div()
                        .font_family("Menlo")
                        .text_xs()
                        .text_color(rgb(0xf87171))
                        .child(format!("-{}", file.deletions)),
                );
        }
        if file.status != DiffFileStatus::Deleted
            && !self.state.editors.editors.is_empty()
            && let Some(ws) = self
                .state
                .active_session()
                .map(|s| s.workspace_path.clone())
                .filter(|p| !p.trim().is_empty())
        {
            let open_rel = path.to_string();
            let open_entity = view_entity.clone();
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-file-open-{ix}")))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x27272a))
                    .hover(|s| s.bg(rgb(0x3f3f46)))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(rgb(0xe4e4e7))
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let ws_c = ws.clone();
                        let rel_c = open_rel.clone();
                        open_entity.update(cx, |this, cx| {
                            this.handle_open_file_in_editor(ws_c, rel_c, None, None, cx);
                        });
                    })
                    .child("Mở"),
            );
        }
        right = right.child(
            div()
                .w(px(14.0))
                .flex()
                .justify_center()
                .text_xs()
                .text_color(rgb(0xa1a1aa))
                .child(if expanded { "▾" } else { "▸" }),
        );

        let toggle_path = path.to_string();
        let header_card = div()
            .id(SharedString::from(format!("diff-file-hdr-{ix}-{path}")))
            .w_full()
            .min_w(px(0.0))
            .px(px(10.0))
            .py(px(8.0))
            .border_1()
            .border_color(if expanded {
                rgb(0x3f3f46)
            } else {
                rgb(0x27272a)
            })
            .bg(rgb(0x18181b))
            .hover(|style| style.bg(rgb(0x222226)))
            .cursor_pointer()
            .when(expanded, |el| el.rounded_t(px(6.0)))
            .when(!expanded, |el| el.rounded(px(6.0)))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .on_click(move |_event, _window, cx| {
                let target = toggle_path.clone();
                view_entity.update(cx, |this, cx| {
                    this.handle_toggle_diff_file(target, cx);
                });
            })
            .child(left)
            .child(right);

        div().w_full().pt(px(8.0)).child(header_card)
    }

    fn render_diff_file_status(
        &self,
        ix: usize,
        path: &str,
        message: &str,
        is_error: bool,
        is_last: bool,
        view_entity: Entity<Self>,
    ) -> Div {
        let mut row = div()
            .w_full()
            .min_w(px(0.0))
            .px(px(14.0))
            .py(px(8.0))
            .border_x_1()
            .border_color(rgb(0x27272a))
            .bg(if is_error {
                rgb(0x2a1215)
            } else {
                rgb(0x111113)
            })
            .when(is_last, |el| el.border_b_1().rounded_b(px(6.0)))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_xs()
                    .text_color(if is_error {
                        rgb(0xfca5a5)
                    } else {
                        rgb(0xa1a1aa)
                    })
                    .child(message.to_string()),
            );

        if is_error {
            let retry_path = path.to_string();
            row = row.child(
                div()
                    .id(SharedString::from(format!("diff-file-retry-{ix}-{path}")))
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(rgb(0x991b1b))
                    .bg(rgb(0x450a0a))
                    .hover(|style| style.bg(rgb(0x7f1d1d)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xfecaca))
                    .on_click(move |_event, _window, cx| {
                        let target = retry_path.clone();
                        view_entity.update(cx, |this, cx| {
                            this.handle_retry_diff_file(target, cx);
                        });
                    })
                    .child("Thử lại"),
            );
        }

        row
    }

    fn render_diff_hunk_header(&self, header: &str, is_last: bool) -> Div {
        div()
            .w_full()
            .min_w(px(0.0))
            .overflow_x_hidden()
            .px(px(10.0))
            .py(px(4.0))
            .border_x_1()
            .border_color(rgb(0x27272a))
            .bg(rgba(0x1d4ed826))
            .when(is_last, |el| el.border_b_1().rounded_b(px(6.0)))
            .font_family("Menlo")
            .text_xs()
            .text_color(rgb(0x93c5fd))
            .child(header.to_string())
    }

    fn render_diff_line(
        &self,
        path: &str,
        hunk_idx: usize,
        line_idx: usize,
        is_last: bool,
        view_entity: Entity<Self>,
    ) -> Div {
        let Some(line) = self
            .state
            .active_diff_state()
            .and_then(|diff| diff.file_patches.get(path))
            .and_then(|patch| patch.hunks.get(hunk_idx))
            .and_then(|hunk| hunk.lines.get(line_idx))
        else {
            return div();
        };
        let is_deleted = self
            .state
            .active_diff_state()
            .and_then(|diff| diff.summary.as_ref())
            .and_then(|sum| sum.files.iter().find(|f| f.path == path))
            .is_some_and(|f| f.status == DiffFileStatus::Deleted);
        let can_jump_line = !is_deleted
            && line.new_line > 0
            && ProjectManagerState::resolve_default_editor(&self.state.editors)
                .is_some_and(|e| e.supports_line_jump);
        let jump_ws = self
            .state
            .active_session()
            .map(|s| s.workspace_path.clone())
            .filter(|p| !p.trim().is_empty());

        let (row_bg, sign, sign_color, content_color) = match line.line_type {
            DiffLineType::Add => (rgba(0x16a34a26), "+", rgb(0x4ade80), rgb(0xdcfce7)),
            DiffLineType::Del => (rgba(0xdc262626), "-", rgb(0xf87171), rgb(0xfee2e2)),
            DiffLineType::Context => (rgba(0x111113ff), " ", rgb(0x71717a), rgb(0xd4d4d8)),
        };

        let old_num = if line.old_line > 0 {
            line.old_line.to_string()
        } else {
            String::new()
        };
        let new_num = if line.new_line > 0 {
            line.new_line.to_string()
        } else {
            String::new()
        };
        let content_text = if line.content.is_empty() {
            " ".to_string()
        } else {
            line.content.clone()
        };

        div()
            .w_full()
            .min_w(px(0.0))
            .min_h(px(18.0))
            .px(px(6.0))
            .py(px(1.0))
            .border_x_1()
            .border_color(rgb(0x27272a))
            .bg(row_bg)
            .when(is_last, |el| el.border_b_1().rounded_b(px(6.0)))
            .flex()
            .items_start()
            .font_family("Menlo")
            .text_xs()
            .child(
                div()
                    .w(px(40.0))
                    .flex_shrink_0()
                    .pr(px(6.0))
                    .flex()
                    .justify_end()
                    .text_color(rgb(0x71717a))
                    .child(old_num),
            )
            .child(if let Some(ws) = jump_ws.filter(|_| can_jump_line) {
                let rel = path.to_string();
                let line_no = line.new_line;
                div()
                    .id(SharedString::from(format!(
                        "diff-ln-{hunk_idx}-{line_idx}-{line_no}"
                    )))
                    .w(px(40.0))
                    .flex_shrink_0()
                    .pr(px(6.0))
                    .flex()
                    .justify_end()
                    .cursor_pointer()
                    .text_color(rgb(0x93c5fd))
                    .hover(|s| s.underline())
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let ws_c = ws.clone();
                        let rel_c = rel.clone();
                        view_entity.update(cx, |this, cx| {
                            this.handle_open_file_in_editor(
                                ws_c,
                                rel_c,
                                usize::try_from(line_no).ok(),
                                None,
                                cx,
                            );
                        });
                    })
                    .child(new_num)
                    .into_any_element()
            } else {
                div()
                    .w(px(40.0))
                    .flex_shrink_0()
                    .pr(px(6.0))
                    .flex()
                    .justify_end()
                    .text_color(rgb(0x71717a))
                    .child(new_num)
                    .into_any_element()
            })
            .child(
                div()
                    .w(px(16.0))
                    .flex_shrink_0()
                    .flex()
                    .justify_center()
                    .text_color(sign_color)
                    .child(sign),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_x_hidden()
                    .text_color(content_color)
                    .child(content_text),
            )
    }

    fn render_diff_file_truncated(&self, is_last: bool) -> Div {
        div()
            .w_full()
            .min_w(px(0.0))
            .px(px(12.0))
            .py(px(6.0))
            .border_x_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x271c0c))
            .when(is_last, |el| el.border_b_1().rounded_b(px(6.0)))
            .text_xs()
            .text_color(rgb(0xfcd34d))
            .child("Nội dung diff đã được rút gọn do kích thước tệp lớn.")
    }

    fn render_status_banners(&self, cx: &mut Context<Self>) -> Option<Div> {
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
                (rgb(0x166534), rgb_alpha(0x16a34a, 0x1c), rgb(0x86efac))
            } else {
                (rgb(0x7f1d1d), rgb_alpha(0xdc2626, 0x20), rgb(0xfca5a5))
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
                    .border_color(rgb(0x7f1d1d))
                    .bg(rgb(0x2a1215))
                    .text_xs()
                    .text_color(rgb(0xfca5a5))
                    .child(format!("Lỗi: {err}")),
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
                    .border_color(rgb(0x7f1d1d))
                    .bg(rgb(0x2a1215))
                    .text_xs()
                    .text_color(rgb(0xfca5a5))
                    .child(format!("Lỗi phiên: {err}")),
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
                    .border_color(rgb(0x7f1d1d))
                    .bg(rgb(0x2a1215))
                    .text_xs()
                    .text_color(rgb(0xfca5a5))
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
                        rgb(0x78350f)
                    } else {
                        rgb(0x7f1d1d)
                    })
                    .bg(if is_warning {
                        rgb(0x271c0c)
                    } else {
                        rgb(0x2a1215)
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
                                rgb(0xfcd34d)
                            } else {
                                rgb(0xfca5a5)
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
                            .hover(|style| style.bg(rgb_alpha(0xffffff, 0x14)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(0xd4d4d8))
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
                format!("Lỗi workflow: {err}"),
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
                    .border_color(rgb(0x78350f))
                    .bg(rgb(0x271c0c))
                    .text_xs()
                    .text_color(rgb(0xfcd34d))
                    .child(format!("Cảnh báo: {summary}")),
            );
        }
        Some(strip)
    }

    fn render_streaming_turn(
        &self,
        turn: &StreamingTurn,
        now_ms: i64,
        view_entity: &Entity<Self>,
    ) -> Div {
        let rel_time = format_relative_time(turn.started_at_ms, now_ms);

        let mut user_prompt_area = div()
            .w_full()
            .min_w(px(0.0))
            .text_sm()
            .text_color(rgb(0xf4f4f5))
            .child(turn.user_prompt.clone());
        if !turn.attachments.is_empty() {
            let ws_path = self
                .state
                .selected_session_id
                .as_deref()
                .and_then(|sid| find_session_workspace_path(&self.state, sid));
            user_prompt_area = user_prompt_area.child(self.render_message_attachments(
                &turn.attachments,
                ws_path.as_deref(),
                view_entity,
            ));
        }

        let user_bubble = div().w_full().flex().justify_end().child(
            div()
                .w_full()
                .max_w(px(720.0))
                .p(px(12.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(rgb(0x1e40af))
                .bg(rgb(0x172554))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .w_full()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0x93c5fd))
                                .child("Bạn"),
                        )
                        .when(!rel_time.is_empty(), |el| {
                            el.child(div().text_xs().text_color(rgb(0x71717a)).child(rel_time))
                        }),
                )
                .child(user_prompt_area),
        );

        let mut assistant_meta = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xa1a1aa))
                            .child("Antigravity"),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(rgb_alpha(0x22c55e, 0x55))
                            .bg(rgb_alpha(0x22c55e, 0x22))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x22c55e))
                            .child("Đang chạy"),
                    ),
            );

        if !turn.activity.trim().is_empty() {
            assistant_meta = assistant_meta.child(
                div()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x27272a))
                    .text_xs()
                    .text_color(rgb(0x93c5fd))
                    .child(truncate_chars(&turn.activity, TOOL_SUMMARY_MAX_CHARS)),
            );
        }

        let mut assistant_bubble = div()
            .w_full()
            .max_w(px(860.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(rgb_alpha(0x22c55e, 0x55))
            .bg(rgb(0x18181b))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(assistant_meta);

        if !turn.thinking_text.trim().is_empty() {
            assistant_bubble = assistant_bubble.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(0x27272a))
                    .bg(rgb(0x111113))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xa1a1aa))
                            .child("Thinking"),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .text_xs()
                            .text_color(rgb(0xd4d4d8))
                            .child(turn.thinking_text.clone()),
                    ),
            );
        }

        if !turn.assistant_text.is_empty() {
            assistant_bubble = assistant_bubble.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_sm()
                    .text_color(rgb(0xf4f4f5))
                    .child(turn.assistant_text.clone()),
            );
        } else if turn.thinking_text.trim().is_empty() {
            assistant_bubble = assistant_bubble.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_sm()
                    .text_color(rgb(0xa1a1aa))
                    .child("Đang suy nghĩ..."),
            );
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(user_bubble)
            .child(div().w_full().flex().child(assistant_bubble))
    }

    fn render_pending_permissions(
        &self,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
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
                .border_color(rgb(0x27272a))
                .bg(rgb(0x0b0b0e))
                .child(cards),
        )
    }

    fn render_permission_card(
        &self,
        perm: &PendingPermissionInfo,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> Div {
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
                    .border_color(rgb_alpha(0xf59e0b, 0x66))
                    .bg(rgb_alpha(0xf59e0b, 0x26))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xf59e0b))
                    .child("Cần duyệt"),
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
                    .border_color(rgb_alpha(0x06b6d4, 0x66))
                    .bg(rgb_alpha(0x06b6d4, 0x20))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x67e8f9))
                    .child(sub_badge),
            );
        }
        header_left = header_left.child(
            div()
                .truncate()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xfef3c7))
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
                        .text_color(rgb(0xa1a1aa))
                        .child(rel_time),
                )
            });

        let mut card = div()
            .w_full()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(rgb_alpha(0xf59e0b, 0x88))
            .bg(rgb(0x1c160b))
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
                    .text_color(rgb(0xfde68a))
                    .child(perm.summary.clone()),
            );
        }

        if !perm.args_json.trim().is_empty() {
            let toggle_id = perm_id.clone();
            let toggle_label = if expanded {
                "Ẩn đối số ▾"
            } else {
                "Xem đối số ▸"
            };
            card = card.child(
                div().flex().child(
                    div()
                        .id(SharedString::from(format!("perm-args-toggle-{perm_id}")))
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .bg(rgb(0x272013))
                        .hover(|style| style.bg(rgb(0x3a2e1a)))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(0xfcd34d))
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
                        .border_color(rgb(0x3f3f46))
                        .bg(rgb(0x09090b))
                        .text_xs()
                        .text_color(rgb(0xd4d4d8))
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
                    .bg(rgb(0x16a34a))
                    .hover(|style| style.bg(rgb(0x15803d)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xffffff))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_permission_decision(&allow_id, true, cx);
                    }))
                    .child("Cho phép"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("perm-deny-{perm_id}")))
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(rgb(0xdc2626))
                    .hover(|style| style.bg(rgb(0xb91c1c)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xffffff))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_permission_decision(&deny_id, false, cx);
                    }))
                    .child("Từ chối"),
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
                    .border_color(rgb_alpha(0x06b6d4, 0x66))
                    .bg(rgb_alpha(0x06b6d4, 0x1e))
                    .hover(|style| style.bg(rgb_alpha(0x06b6d4, 0x33)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x67e8f9))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.handle_open_subagent(parent_id.clone(), sub_id.clone(), window, cx);
                    }))
                    .child("Xem subagent"),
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
                    .border_color(rgb_alpha(0xf59e0b, 0x66))
                    .bg(rgb_alpha(0xf59e0b, 0x26))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xf59e0b))
                    .child(format!(
                        "Hỏi đáp · {}/{}",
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
                    .border_color(rgb_alpha(0x3b82f6, 0x66))
                    .bg(rgb_alpha(0x3b82f6, 0x22))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x93c5fd))
                    .child("Chọn nhiều"),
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
                    .border_color(rgb_alpha(0x06b6d4, 0x66))
                    .bg(rgb_alpha(0x06b6d4, 0x20))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x67e8f9))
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
                        .text_color(rgb(0xa1a1aa))
                        .child(rel_time),
                )
            });

        let mut card = div()
            .w_full()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(rgb_alpha(0xf59e0b, 0x88))
            .bg(rgb(0x1c160b))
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
                    .text_color(rgb(0xf4f4f5))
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
                        .border_color(rgb(0x3b82f6))
                        .bg(rgb(0x2563eb))
                        .text_size(px(10.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xffffff))
                        .child("✓");
                } else {
                    marker = marker.border_color(rgb(0x52525b)).bg(rgb(0x18181b));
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
                        rgb_alpha(0x3b82f6, 0x80)
                    } else {
                        rgb(0x27272a)
                    })
                    .bg(if is_selected {
                        rgb_alpha(0x2563eb, 0x26)
                    } else {
                        rgb(0x18181b)
                    })
                    .hover(move |style| {
                        style.bg(if is_selected {
                            rgb_alpha(0x2563eb, 0x36)
                        } else {
                            rgb(0x27272a)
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
                                        rgb(0xffffff)
                                    } else {
                                        rgb(0xe4e4e7)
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
                            .border_color(rgb_alpha(0x22c55e, 0x66))
                            .bg(rgb_alpha(0x22c55e, 0x22))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x4ade80))
                            .child("Đề xuất"),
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
                        .border_color(rgb(0x3f3f46))
                        .bg(rgb(0x18181b))
                        .hover(|style| style.bg(rgb(0x27272a)))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(0xd4d4d8))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.handle_select_wizard_card(activate_id.clone(), window, cx);
                        }))
                        .child("Chọn để trả lời thẻ này"),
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
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x27272a))
                    .hover(|style| style.bg(rgb(0x3f3f46)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xe4e4e7))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_step_question(&back_id, -1, total, cx);
                    }))
                    .child("Quay lại"),
            );
        }

        let primary_label = if is_last {
            "Gửi câu trả lời"
        } else {
            "Tiếp theo"
        };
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
                .bg(rgb(0x2563eb))
                .hover(|style| style.bg(rgb(0x1d4ed8)))
                .cursor_pointer()
                .text_color(rgb(0xffffff))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if is_last {
                        this.handle_submit_question_answers(&next_id, cx);
                    } else {
                        this.handle_step_question(&next_id, 1, total, cx);
                    }
                }));
        } else {
            primary_btn = primary_btn.bg(rgb(0x27272a)).text_color(rgb(0x71717a));
        }

        let skip_id = perm_id.clone();
        let skip_btn = div()
            .id(SharedString::from(format!("wizard-skip-{perm_id}")))
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(rgb(0xdc2626))
            .hover(|style| style.bg(rgb(0xb91c1c)))
            .cursor_pointer()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(0xffffff))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.handle_permission_decision(&skip_id, false, cx);
            }))
            .child("Bỏ qua");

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
                    .border_color(rgb_alpha(0x06b6d4, 0x66))
                    .bg(rgb_alpha(0x06b6d4, 0x1e))
                    .hover(|style| style.bg(rgb_alpha(0x06b6d4, 0x33)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x67e8f9))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.handle_open_subagent(parent_id.clone(), sub_id.clone(), window, cx);
                    }))
                    .child("Xem subagent"),
            );
        }
        card.child(actions)
    }

    fn render_external_running_notice(&self, active_session: Option<&Session>) -> Option<Div> {
        if !should_show_external_running_notice(&self.state, active_session) {
            return None;
        }
        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(16.0))
                .py(px(6.0))
                .border_t_1()
                .border_color(rgb(0x27272a))
                .bg(rgb(0x14181f))
                .text_xs()
                .text_color(rgb(0x93c5fd))
                .child(
                    "Phiên này đang có trạng thái hoạt động từ ứng dụng khác — bạn vẫn có thể gửi nếu phiên đã xong.",
                ),
        )
    }

    fn render_composer_queue_strip(&self, cx: &mut Context<Self>) -> Option<Div> {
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
            format!("Hàng chờ ({count}) · Tự gửi khi xong")
        } else {
            format!("Hàng chờ ({count}) · Đang tạm dừng")
        };

        let mut header = div()
            .px(px(10.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if is_local_turn_active {
                        rgb(0x93c5fd)
                    } else {
                        rgb(0xfcd34d)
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
                    .bg(rgb(0x27272a))
                    .hover(|style| style.bg(rgb(0x3f3f46)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xfca5a5))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_clear_queued_prompts(clear_sid.clone(), cx);
                    }))
                    .child("Xóa hết"),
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
                        .text_color(rgb(0x71717a))
                        .child(format!("#{}", idx + 1)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_xs()
                        .text_color(rgb(0xe4e4e7))
                        .child(preview),
                );

            if !item.attachments.is_empty() {
                left = left.child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(rgb(0x1e293b))
                        .text_xs()
                        .text_color(rgb(0x7dd3fc))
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
                        .bg(rgb(0x27272a))
                        .text_xs()
                        .text_color(rgb(0x93c5fd))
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
                        .bg(rgb(0x1e3a8a))
                        .hover(|style| style.bg(rgb(0x1d4ed8)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xdbeafe))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_send_queued_now(send_sid.clone(), q_id, cx);
                        }))
                        .child("Gửi ngay"),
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
                        .bg(rgb(0x27272a))
                        .hover(|style| style.bg(rgb(0x3f3f46)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xe4e4e7))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.handle_edit_queued_prompt(edit_sid.clone(), q_id, window, cx);
                        }))
                        .child("Sửa"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("queue-remove-{q_id}")))
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(rgb(0x2a1215))
                        .hover(|style| style.bg(rgb(0x7f1d1d)))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xfca5a5))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_remove_queued_prompt(remove_sid.clone(), q_id, cx);
                        }))
                        .child("Xóa"),
                );

            list_box = list_box.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(0x27272a))
                    .bg(rgb(0x18181b))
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
                .border_color(rgb(0x27272a))
                .bg(rgb(0x0b0b0e))
                .child(
                    div()
                        .w_full()
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(rgb(0x27272a))
                        .bg(rgb(0x111113))
                        .flex()
                        .flex_col()
                        .child(header)
                        .child(list_box),
                ),
        )
    }

    fn render_composer_picker_popover(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.state.composer_eligibility().is_editable() {
            return None;
        }
        if self.state.agent_picker_open && self.state.new_session_draft.is_none() {
            Some(self.render_agent_picker_popover(cx))
        } else if self.state.model_picker_open {
            Some(self.render_model_picker_popover(cx))
        } else if self.state.skill_picker_open {
            Some(self.render_skill_picker_popover(cx))
        } else {
            self.render_composer_attach_popover(cx)
        }
    }

    fn render_agent_picker_popover(&self, cx: &mut Context<Self>) -> Div {
        let current_agent = self
            .state
            .active_session()
            .map(|sess| sess.agent_type.clone())
            .unwrap_or(AgentType::Antigravity);
        let target_agent = self.state.active_composer_agent_type();

        let header = div()
            .px(px(10.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xe4e4e7))
                    .child("Chọn Agent cho lượt gửi này"),
            )
            .child(
                div()
                    .id("agent-picker-close-btn")
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x18181b))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_close_composer_pickers(cx);
                    }))
                    .child("Đóng"),
            );

        let mut list = div().p(px(6.0)).flex().flex_col().gap(px(3.0));
        for agent in [
            AgentType::Antigravity,
            AgentType::Cline,
            AgentType::Cursor,
            AgentType::Devin,
            AgentType::OpenCode,
            AgentType::Codex,
        ] {
            let is_selected = agent == target_agent;
            let is_current = agent == current_agent;
            let row_id = match agent {
                AgentType::Antigravity => "agent-picker-row-antigravity",
                AgentType::Cline => "agent-picker-row-cline",
                AgentType::Cursor => "agent-picker-row-cursor",
                AgentType::Devin => "agent-picker-row-devin",
                AgentType::OpenCode => "agent-picker-row-opencode",
                AgentType::Codex => "agent-picker-row-codex",
                _ => "agent-picker-row-other",
            };
            let label = agent.display_name().to_string();
            let chosen = agent.clone();
            let mut row = div()
                .id(row_id)
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .bg(if is_selected {
                    rgb(0x1e3a8a)
                } else {
                    rgb(0x18181b)
                })
                .hover(move |style| {
                    style.bg(if is_selected {
                        rgb(0x1d4ed8)
                    } else {
                        rgb(0x27272a)
                    })
                })
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.handle_set_session_target_agent(chosen.clone(), cx);
                }))
                .child(
                    div()
                        .text_xs()
                        .font_weight(if is_selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_selected {
                            rgb(0xdbeafe)
                        } else {
                            rgb(0xe4e4e7)
                        })
                        .child(label),
                );
            if is_current {
                row = row.child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgb(0x93c5fd))
                        .child("Hiện tại"),
                );
            }
            list = list.child(row);
        }

        let hint = div()
            .px(px(10.0))
            .py(px(5.0))
            .border_t_1()
            .border_color(rgb(0x27272a))
            .text_size(px(10.0))
            .text_color(rgb(0xa1a1aa))
            .child("Chuyển agent sẽ tự động bàn giao ngữ cảnh delta ở lượt gửi này.");

        div().w_full().px(px(16.0)).pb(px(4.0)).child(
            div()
                .w_full()
                .max_w(px(340.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(rgb(0x27272a))
                .bg(rgb(0x111113))
                .flex()
                .flex_col()
                .child(header)
                .child(list)
                .child(hint),
        )
    }

    fn render_composer_attach_popover(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.state.workflows.attach_popover_open || is_workflow_attach_disabled(&self.state) {
            return None;
        }

        let templates = &self.state.workflows.templates;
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

        let header = div()
            .px(px(10.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xe4e4e7))
                    .child("Gắn chuỗi Workflow (+ Chain steps)"),
            )
            .child(
                div()
                    .id("wf-attach-popover-close-btn")
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x18181b))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_close_composer_pickers(cx);
                    }))
                    .child("✕"),
            );

        let mut quick_actions = div()
            .p(px(6.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .id("wf-attach-custom")
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(rgb(0x18181b))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.open_workflow_attach_modal_with_draft(
                            Some(WorkflowAttachDraft::from_custom()),
                            window,
                            cx,
                        );
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xf4f4f5))
                                    .child("Custom follow-up steps"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0xa1a1aa))
                                    .child("Tạo nhanh các bước nối tiếp và chỉnh sửa ngay"),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0x93c5fd))
                            .child("Mở editor →"),
                    ),
            );

        if let Some(target_opt) = handoff_opt {
            let target_id = target_opt.id.clone();
            let target_subtitle = format!(
                "Chuyển tiếp sang \"{}\" · {}",
                truncate_chars(&target_opt.title, 28),
                target_opt.status_hint
            );
            quick_actions = quick_actions.child(
                div()
                    .id("wf-attach-handoff")
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(rgb(0x18181b))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_click(cx.listener(move |this, _event, window, cx| {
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
                            .flex_col()
                            .gap(px(1.0))
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xf4f4f5))
                                    .child("Hand off to existing session"),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(0xa1a1aa))
                                    .child(target_subtitle),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0x93c5fd))
                            .child("Mở editor →"),
                    ),
            );
        } else {
            quick_actions = quick_actions.child(
                div()
                    .id("wf-attach-handoff")
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(rgb(0x141417))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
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
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0x71717a))
                                    .child("Hand off to existing session"),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(0x52525b))
                                    .child("Không có phiên Antigravity khác khả dụng"),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0x52525b))
                            .child("Không khả dụng"),
                    ),
            );
        }

        let mut list_box = div()
            .id("wf-attach-templates-scroll")
            .w_full()
            .max_h(px(248.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(3.0));

        if templates.is_empty() {
            list_box = list_box.child(
                div()
                    .px(px(8.0))
                    .py(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .child("Chưa có Template — dùng Custom follow-up steps hoặc tạo Template trong Workflows."),
                    )
                    .child(
                        div()
                            .flex()
                            .child(
                                header_button("wf-attach-open-workflows", "Mở Workflows", false)
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.handle_open_workflows(
                                            WorkflowTab::Templates,
                                            None,
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            );
        } else {
            list_box = list_box.child(
                div()
                    .px(px(4.0))
                    .pb(px(2.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x71717a))
                    .child(format!("Template đã lưu ({})", templates.len())),
            );
            for tpl in templates {
                let tpl_clone = tpl.clone();
                let is_selected = active_template_id == Some(tpl.id.as_str());
                let step_label = format!("{} bước", tpl.steps.len());
                let default_proj = tpl.default_project_name.trim().to_string();

                let mut left = div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_selected {
                                rgb(0xffffff)
                            } else {
                                rgb(0xe4e4e7)
                            })
                            .child(tpl.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0x71717a))
                            .child(format!("· {step_label}")),
                    );
                if !default_proj.is_empty() {
                    left = left.child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(rgb(0x27272a))
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .child(default_proj),
                    );
                }

                let mut row = div()
                    .id(SharedString::from(format!("wf-attach-template-{}", tpl.id)))
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if is_selected {
                        rgb_alpha(0x3b82f6, 0x80)
                    } else {
                        rgb(0x18181b)
                    })
                    .bg(if is_selected {
                        rgb_alpha(0x2563eb, 0x33)
                    } else {
                        rgb(0x18181b)
                    })
                    .hover(move |style| {
                        style.bg(if is_selected {
                            rgb_alpha(0x2563eb, 0x44)
                        } else {
                            rgb(0x27272a)
                        })
                    })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state
                            .workflows
                            .set_attach(Some(WorkflowAttachDraft::from_template(&tpl_clone)));
                        this.sync_composer_state(cx);
                        cx.notify();
                    }))
                    .child(left);

                if is_selected {
                    row = row.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x93c5fd))
                            .child("✓"),
                    );
                }

                list_box = list_box.child(row);
            }
        }

        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(16.0))
                .pt(px(8.0))
                .pb(px(4.0))
                .border_t_1()
                .border_color(rgb(0x27272a))
                .bg(rgb(0x0b0b0e))
                .child(
                    div()
                        .w_full()
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(rgb(0x3f3f46))
                        .bg(rgb(0x111113))
                        .flex()
                        .flex_col()
                        .child(header)
                        .child(quick_actions)
                        .child(list_box),
                ),
        )
    }

    fn render_composer_attach_chip(&self, attach_disabled: bool, cx: &mut Context<Self>) -> Div {
        let Some(attach) = self.state.workflows.attach.as_ref() else {
            return div();
        };

        let has_composer_attachments =
            !ready_prompt_attachments(&composer_attachment_items(&self.state)).is_empty();
        let preview =
            attach.preview_steps(self.composer.read(cx).content(), has_composer_attachments);
        let preview_text = if preview.is_empty() {
            "Chưa có bước nào".to_string()
        } else {
            format!("Thứ tự chạy: {}", preview.join(" → "))
        };
        let header_title = format!("{} · {} bước", attach.title_label(), attach.steps.len());
        let is_append = attach.combine_mode == WorkflowAttachCombineMode::Append;
        let chip_btn = |id: &'static str, label: &'static str, active: bool| -> Stateful<Div> {
            if attach_disabled {
                div()
                    .id(id)
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(rgb(0x18181b))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x52525b))
                    .flex_shrink_0()
                    .child(label)
            } else {
                header_button(id, label, active)
            }
        };

        let top_row =
            div()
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
                                .border_color(rgb_alpha(0x3b82f6, 0x55))
                                .bg(rgb_alpha(0x2563eb, 0x26))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0x93c5fd))
                                .child("⛓ Workflow"),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xf4f4f5))
                                .child(header_title),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            chip_btn("composer-wf-mode-append", "Nối sau prompt", is_append).when(
                                !attach_disabled,
                                |btn| {
                                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                                        if let Some(draft) = &mut this.state.workflows.attach {
                                            draft.combine_mode = WorkflowAttachCombineMode::Append;
                                            draft.error = None;
                                            cx.notify();
                                        }
                                    }))
                                },
                            ),
                        )
                        .child(
                            chip_btn("composer-wf-mode-vars", "Dùng prompt làm biến", !is_append)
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
                        )
                        .child(chip_btn("composer-wf-chip-edit", "Sửa bước", false).when(
                            !attach_disabled,
                            |btn| {
                                btn.on_click(cx.listener(|this, _event, window, cx| {
                                    this.open_workflow_attach_modal(window, cx);
                                }))
                            },
                        ))
                        .child(
                            chip_btn(
                                "composer-wf-chip-save-template",
                                "Lưu thành template",
                                false,
                            )
                            .when(!attach_disabled, |btn| {
                                btn.on_click(cx.listener(|this, _event, window, cx| {
                                    this.open_workflow_template_modal_from_attach(window, cx);
                                }))
                            }),
                        )
                        .child(
                            div()
                                .id("composer-wf-chip-remove")
                                .px(px(6.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(rgb(0x27272a))
                                .hover(|style| style.bg(rgb(0x7f1d1d)))
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xd4d4d8))
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.state.workflows.set_attach(None);
                                    this.sync_composer_state(cx);
                                    cx.notify();
                                }))
                                .child("×"),
                        ),
                );

        let mut card = div()
            .w_full()
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(rgb_alpha(0x3b82f6, 0x55))
            .bg(rgb_alpha(0x1e3a8a, 0x1a))
            .flex()
            .flex_col()
            .gap(px(5.0));

        if let Some(err) = attach.error.as_deref() {
            card = card.child(metadata_error_banner(err));
        }

        card.child(top_row).child(
            div()
                .w_full()
                .truncate()
                .text_xs()
                .text_color(rgb(0xa1a1aa))
                .child(preview_text),
        )
    }

    fn render_model_picker_popover(&self, cx: &mut Context<Self>) -> Div {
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
        let default_row_label = if active_agent == AgentType::Antigravity {
            "Mặc định (ACP)".to_string()
        } else {
            format!("Mặc định ({})", active_agent.display_name())
        };

        let header = div()
            .px(px(10.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xe4e4e7))
                    .child(format!("Chọn Model · {}", active_agent.display_name())),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .id("model-picker-refresh-btn")
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(rgb(0x3f3f46))
                            .bg(rgb(0x18181b))
                            .hover(|style| style.bg(rgb(0x27272a)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(if is_refreshing {
                                rgb(0x71717a)
                            } else {
                                rgb(0xd4d4d8)
                            })
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.handle_refresh_models(cx);
                            }))
                            .child(if is_refreshing {
                                "Đang tải..."
                            } else {
                                "Làm mới"
                            }),
                    )
                    .child(
                        div()
                            .id("model-picker-close-btn")
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(rgb(0x18181b))
                            .hover(|style| style.bg(rgb(0x27272a)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.handle_close_composer_pickers(cx);
                            }))
                            .child("✕"),
                    ),
            );

        let mut list_box = div()
            .id("model-picker-scroll")
            .w_full()
            .max_h(px(220.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(3.0));

        if let Some(err) = self.state.models_refresh_error.as_deref() {
            list_box = list_box.child(
                div()
                    .w_full()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(rgb_alpha(0x7f1d1d, 0x40))
                    .text_xs()
                    .text_color(rgb(0xfca5a5))
                    .child(err.to_string()),
            );
        }

        let mut default_left = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .flex_1()
            .min_w(px(0.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if default_selected {
                        rgb(0xffffff)
                    } else {
                        rgb(0xe4e4e7)
                    })
                    .child(default_row_label),
            );
        let default_subtitle_id = if default_selected {
            active_effective.as_deref().or(agent_default_id.as_deref())
        } else {
            agent_default_id.as_deref()
        };
        if let Some(default_id) = default_subtitle_id {
            let label = self
                .state
                .model_display_label_for_agent(&active_agent, Some(default_id));
            default_left = default_left.child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_xs()
                    .text_color(rgb(0x71717a))
                    .child(format!("· {label}")),
            );
        }

        let mut default_row = div()
            .id("model-option-default")
            .w_full()
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if default_selected {
                rgb_alpha(0x3b82f6, 0x80)
            } else {
                rgb(0x18181b)
            })
            .bg(if default_selected {
                rgb_alpha(0x2563eb, 0x33)
            } else {
                rgb(0x18181b)
            })
            .hover(move |style| {
                style.bg(if default_selected {
                    rgb_alpha(0x2563eb, 0x44)
                } else {
                    rgb(0x27272a)
                })
            })
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.handle_select_model(None, cx);
            }))
            .child(default_left);

        if default_selected {
            default_row = default_row.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0x93c5fd))
                    .child("✓"),
            );
        }
        list_box = list_box.child(default_row);

        if agent_models.is_empty() {
            let mut note = div()
                .w_full()
                .px(px(8.0))
                .py(px(6.0))
                .flex()
                .flex_col()
                .gap(px(3.0));
            if let Some(current_id) = active_effective.as_deref() {
                note = note.child(div().text_xs().text_color(rgb(0xa1a1aa)).child(format!(
                    "Model hiện tại: {}",
                    self.state
                        .model_display_label_for_agent(&active_agent, Some(current_id))
                )));
            }
            note = note.child(div().text_xs().text_color(rgb(0x71717a)).child(format!(
                "Chưa có danh sách model cho {}. Bấm Làm mới để tải danh sách từ CLI.",
                active_agent.display_name()
            )));
            list_box = list_box.child(note);
        } else {
            for (idx, model) in agent_models.iter().enumerate() {
                let is_selected =
                    has_explicit_override && active_effective.as_deref() == Some(model.id.as_str());
                let is_default_tag =
                    model.is_default || agent_default_id.as_deref() == Some(model.id.as_str());
                let display_name = if model.name.trim().is_empty() {
                    model.id.clone()
                } else {
                    model.name.clone()
                };
                let show_raw_id = display_name != model.id;
                let model_id = model.id.clone();

                let mut left = div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_selected {
                                rgb(0xffffff)
                            } else {
                                rgb(0xe4e4e7)
                            })
                            .child(display_name),
                    );

                if !model.provider.trim().is_empty() {
                    left = left.child(
                        div()
                            .flex_shrink_0()
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(rgb(0x27272a))
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .child(model.provider.clone()),
                    );
                }

                if show_raw_id {
                    left = left.child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .font_family("Menlo")
                            .text_xs()
                            .text_color(rgb(0x71717a))
                            .child(model.id.clone()),
                    );
                }

                if is_default_tag {
                    left = left.child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(rgb(0x27272a))
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .child("Mặc định"),
                    );
                }

                let mut row = div()
                    .id(("model-option", idx))
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if is_selected {
                        rgb_alpha(0x3b82f6, 0x80)
                    } else {
                        rgb(0x18181b)
                    })
                    .bg(if is_selected {
                        rgb_alpha(0x2563eb, 0x33)
                    } else {
                        rgb(0x18181b)
                    })
                    .hover(move |style| {
                        style.bg(if is_selected {
                            rgb_alpha(0x2563eb, 0x44)
                        } else {
                            rgb(0x27272a)
                        })
                    })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_select_model(Some(model_id.clone()), cx);
                    }))
                    .child(left);

                if is_selected {
                    row = row.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x93c5fd))
                            .child("✓"),
                    );
                }

                list_box = list_box.child(row);
            }
        }

        div()
            .w_full()
            .flex_shrink_0()
            .px(px(16.0))
            .pt(px(8.0))
            .pb(px(4.0))
            .border_t_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x0b0b0e))
            .child(
                div()
                    .w_full()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x111113))
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(list_box),
            )
    }

    fn render_skill_picker_popover(&self, cx: &mut Context<Self>) -> Div {
        let skills = self.state.active_skills();
        let header = div()
            .px(px(10.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xe4e4e7))
                    .child(format!("Kỹ năng & Lệnh ({})", skills.len())),
            )
            .child(
                div()
                    .id("skill-picker-close-btn")
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x18181b))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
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
                    .text_color(rgb(0x71717a))
                    .child("Chưa tìm thấy kỹ năng nào."),
            );
        } else {
            for (idx, skill) in skills.into_iter().enumerate() {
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
                            .text_color(rgb(0x93c5fd))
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
                            .bg(rgb_alpha(0x3b82f6, 0x26))
                            .text_xs()
                            .text_color(rgb(0x93c5fd))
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
                            .bg(rgb(0x27272a))
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .child(source.to_string()),
                    );
                }

                let mut row = div()
                    .id(("skill-option", idx))
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(rgb(0x18181b))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.handle_select_skill(skill_name.clone(), window, cx);
                    }))
                    .child(top_row);

                let desc = skill.description.trim();
                if !desc.is_empty() {
                    row = row.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .truncate()
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .child(desc.to_string()),
                    );
                }

                list_box = list_box.child(row);
            }
        }

        div()
            .w_full()
            .flex_shrink_0()
            .px(px(16.0))
            .pt(px(8.0))
            .pb(px(4.0))
            .border_t_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x0b0b0e))
            .child(
                div()
                    .w_full()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x111113))
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(list_box),
            )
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
        let mut strip = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .px(px(16.0))
            .pt(px(8.0))
            .child(wrap);
        if self.state.workflows.attach.is_some() {
            strip = strip.child(
                div()
                    .text_xs()
                    .text_color(rgb(0xfbbf24))
                    .child("Gỡ bớt tệp đính kèm hoặc bỏ gắn ＋ Chain steps để gửi."),
            );
        }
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
                .border_color(rgb(0x3f3f46))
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
                    rgb(0x7f1d1d)
                } else {
                    rgb(0x3f3f46)
                })
                .bg(rgb(0x18181b))
                .flex()
                .items_center()
                .justify_center()
                .text_color(if is_error {
                    rgb(0xf87171)
                } else {
                    rgb(0xa1a1aa)
                })
                .text_size(px(18.0))
                .child(if item.is_image { "🖼" } else { "📄" })
                .into_any_element()
        };

        let mut name_col = div().flex_1().min_w(px(0.0)).flex().flex_col().gap(px(1.0));
        name_col = name_col.child(
            div()
                .truncate()
                .text_xs()
                .text_color(rgb(0xe4e4e7))
                .child(chip_name),
        );
        if is_error {
            name_col = name_col.child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(0xf87171))
                    .child(error_msg.unwrap_or_else(|| "Tải lên thất bại".to_string())),
            );
        } else if !size_label.is_empty() {
            name_col = name_col.child(div().text_xs().text_color(rgb(0x71717a)).child(size_label));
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
                rgb(0x7f1d1d)
            } else {
                rgb(0x3f3f46)
            })
            .bg(if is_error {
                rgb(0x1c0a0a)
            } else {
                rgb(0x18181b)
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
                    .text_color(rgb(0xa1a1aa))
                    .hover(|style| style.bg(rgb(0x3f3f46)).text_color(rgb(0xf4f4f5)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_remove_attachment_chip(client_id, cx);
                    }))
                    .child("×"),
            )
            .into_any_element()
    }

    /// `@` mention popup listing workspace files for the active query.
    fn render_at_mention_popup(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let popup = &self.state.attachments.at_mention;
        if !popup.should_capture_keys() {
            return None;
        }
        let query = popup.query.as_ref()?;
        let mut box_el = div()
            .id("at-mention-popup")
            .mx(px(16.0))
            .mb(px(4.0))
            .max_h(px(220.0))
            .overflow_y_scroll()
            .rounded(px(8.0))
            .border_1()
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x141417))
            .flex()
            .flex_col();
        if popup.loading {
            box_el = box_el.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child("Đang tải tệp…"),
            );
        } else if let Some(err) = &popup.error {
            box_el = box_el.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .text_xs()
                    .text_color(rgb(0xf87171))
                    .child(err.clone()),
            );
        } else if popup.items.is_empty() {
            box_el = box_el.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child(format!("Không có tệp phù hợp với \"@{}\"", query.query)),
            );
        } else {
            for (ix, entry) in popup.items.iter().enumerate() {
                let selected = ix == popup.selected_index;
                let name = entry.name.clone();
                let rel_path = entry.rel_path.clone();
                box_el = box_el.child(
                    div()
                        .id(SharedString::from(format!("at-mention-item-{ix}")))
                        .px(px(10.0))
                        .py(px(5.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .bg(if selected {
                            rgb_alpha(0x2563eb, 0x33)
                        } else {
                            rgb(0x141417)
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.state.attachments.at_mention.selected_index = ix;
                            this.handle_at_mention_confirm(window, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_xs()
                                .text_color(if selected {
                                    rgb(0xbfdbfe)
                                } else {
                                    rgb(0xe4e4e7)
                                })
                                .child(name),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(260.0))
                                .truncate()
                                .text_xs()
                                .text_color(rgb(0x71717a))
                                .child(rel_path),
                        ),
                );
            }
            if popup.truncated {
                box_el = box_el.child(
                    div()
                        .px(px(10.0))
                        .py(px(4.0))
                        .text_xs()
                        .text_color(rgb(0x71717a))
                        .child("Kết quả bị cắt bớt — gõ thêm để lọc."),
                );
            }
        }
        Some(box_el)
    }

    /// Message/streaming attachment row: 96×96 image thumbnails that open the
    /// lightbox, or `[file] name` chips for non-images.
    pub(crate) fn render_message_attachments(
        &self,
        attachments: &[PromptAttachment],
        workspace_path: Option<&str>,
        view_entity: &Entity<Self>,
    ) -> Div {
        let mut wrap = div().flex().flex_wrap().gap(px(6.0));
        for (ix, att) in attachments.iter().enumerate() {
            wrap = wrap.child(self.render_message_attachment(ix, att, workspace_path, view_entity));
        }
        wrap
    }

    fn render_message_attachment(
        &self,
        ix: usize,
        att: &PromptAttachment,
        workspace_path: Option<&str>,
        view_entity: &Entity<Self>,
    ) -> AnyElement {
        let name = attachment_display_name(att).to_string();
        if att.is_image
            && let Some(path) = self.local_image_path_for(att, workspace_path)
        {
            let lightbox_path = path.clone();
            let lightbox_name = name.clone();
            let entity = view_entity.clone();
            return div()
                .id(SharedString::from(format!("msg-att-thumb-{ix}")))
                .w(px(96.0))
                .h(px(96.0))
                .flex_shrink_0()
                .rounded(px(8.0))
                .overflow_hidden()
                .border_1()
                .border_color(rgb(0x3f3f46))
                .cursor_pointer()
                .child(
                    img(path)
                        .w(px(96.0))
                        .h(px(96.0))
                        .object_fit(ObjectFit::Contain),
                )
                .on_click(move |_event, window, cx| {
                    let path = lightbox_path.clone();
                    let name = lightbox_name.clone();
                    let entity = entity.clone();
                    entity.update(cx, |this, cx| {
                        this.open_image_lightbox(path, name, window, cx);
                    });
                })
                .into_any_element();
        }
        div()
            .px(px(7.0))
            .py(px(2.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x27272a))
            .text_xs()
            .text_color(rgb(0xd4d4d8))
            .child(format!("[file] {name}"))
            .into_any_element()
    }

    fn render_composer_bar(&self, cx: &mut Context<Self>) -> Div {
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
        let model_suffix = if is_cline_target { "" } else { " ▾" };
        let model_open = editable && !is_cline_target && self.state.model_picker_open;
        let skill_open = editable && self.state.skill_picker_open;

        let model_chip: AnyElement = if editable && !is_cline_target {
            div()
                .id("composer-model-picker-btn")
                .max_w(px(240.0))
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(if model_open {
                    rgb(0x3b82f6)
                } else {
                    rgb(0x3f3f46)
                })
                .bg(if model_open {
                    rgb_alpha(0x2563eb, 0x33)
                } else {
                    rgb(0x18181b)
                })
                .hover(move |style| {
                    style.bg(if model_open {
                        rgb_alpha(0x2563eb, 0x44)
                    } else {
                        rgb(0x27272a)
                    })
                })
                .cursor_pointer()
                .truncate()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if model_open {
                    rgb(0xbfdbfe)
                } else {
                    rgb(0xd4d4d8)
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_toggle_model_picker(cx);
                }))
                .child(format!("Model: {model_label}{model_suffix}"))
                .into_any_element()
        } else {
            div()
                .id("composer-model-picker-btn-disabled")
                .max_w(px(240.0))
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(0x27272a))
                .bg(rgb(0x141417))
                .truncate()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0x52525b))
                .child(format!("Model: {model_label}{model_suffix}"))
                .into_any_element()
        };

        let skill_btn: AnyElement = if editable {
            div()
                .id("composer-skill-picker-btn")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(if skill_open {
                    rgb(0x3b82f6)
                } else {
                    rgb(0x3f3f46)
                })
                .bg(if skill_open {
                    rgb_alpha(0x2563eb, 0x33)
                } else {
                    rgb(0x18181b)
                })
                .hover(move |style| {
                    style.bg(if skill_open {
                        rgb_alpha(0x2563eb, 0x44)
                    } else {
                        rgb(0x27272a)
                    })
                })
                .cursor_pointer()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if skill_open {
                    rgb(0xbfdbfe)
                } else {
                    rgb(0xd4d4d8)
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_toggle_skill_picker(cx);
                }))
                .child("/ Skill ▾")
                .into_any_element()
        } else {
            div()
                .id("composer-skill-picker-btn-disabled")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(0x27272a))
                .bg(rgb(0x141417))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0x52525b))
                .child("/ Skill ▾")
                .into_any_element()
        };

        let attach_disabled = is_workflow_attach_disabled(&self.state);
        let attach_open = !attach_disabled && self.state.workflows.attach_popover_open;
        let has_attach = self.state.workflows.attach.is_some();

        let mut attach_btn = div()
            .id("composer-workflow-attach-btn")
            .flex_shrink_0()
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(6.0))
            .border_1()
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .child("＋ Chain steps")
            .when(has_attach, |btn| {
                btn.child(
                    div()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(rgb_alpha(0x22c55e, 0x22))
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if attach_disabled {
                            rgb(0x52525b)
                        } else {
                            rgb(0x86efac)
                        })
                        .child("Attached"),
                )
            })
            .child("▾");

        if attach_disabled {
            attach_btn = attach_btn
                .border_color(rgb(0x27272a))
                .bg(rgb(0x141417))
                .text_color(rgb(0x52525b));
        } else {
            attach_btn = attach_btn
                .border_color(if attach_open || has_attach {
                    rgb(0x3b82f6)
                } else {
                    rgb(0x3f3f46)
                })
                .bg(if attach_open {
                    rgb_alpha(0x2563eb, 0x33)
                } else if has_attach {
                    rgb_alpha(0x2563eb, 0x1c)
                } else {
                    rgb(0x18181b)
                })
                .hover(move |style| {
                    style.bg(if attach_open {
                        rgb_alpha(0x2563eb, 0x44)
                    } else {
                        rgb(0x27272a)
                    })
                })
                .cursor_pointer()
                .text_color(if attach_open || has_attach {
                    rgb(0xbfdbfe)
                } else {
                    rgb(0xd4d4d8)
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_toggle_workflow_attach_popover(cx);
                }));
        }

        let file_btn: AnyElement = if editable {
            let file_disabled = has_attach;
            let mut btn = div()
                .id("composer-attach-file-btn")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .child("＋ Tệp");
            if file_disabled {
                btn = btn
                    .border_color(rgb(0x27272a))
                    .bg(rgb(0x141417))
                    .text_color(rgb(0x52525b));
            } else {
                btn = btn
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x18181b))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_color(rgb(0xd4d4d8))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.handle_pick_attachment_files(window, cx);
                    }));
            }
            btn.into_any_element()
        } else {
            div()
                .id("composer-attach-file-btn-disabled")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(0x27272a))
                .bg(rgb(0x141417))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0x52525b))
                .child("＋ Tệp")
                .into_any_element()
        };

        let mention_disabled = !editable || has_attach;
        let mention_btn: AnyElement = if mention_disabled {
            let mut btn = div()
                .id("composer-at-mention-btn-disabled")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(0x27272a))
                .bg(rgb(0x141417))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0x52525b))
                .child("@ File");
            if has_attach {
                btn = btn.tooltip(|_window, cx| {
                    cx.new(|_| ComposerToolbarTooltip {
                        text:
                            "Chưa hỗ trợ đính kèm tệp khi đang gắn chuỗi bước (sẽ có ở nhịp 2E-2)."
                                .into(),
                    })
                    .into()
                });
            }
            btn.into_any_element()
        } else {
            div()
                .id("composer-at-mention-btn")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(0x3f3f46))
                .bg(rgb(0x18181b))
                .hover(|style| style.bg(rgb(0x27272a)))
                .cursor_pointer()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0xd4d4d8))
                .tooltip(|_window, cx| {
                    cx.new(|_| ComposerToolbarTooltip {
                        text: "Chèn @ để tìm tệp workspace".into(),
                    })
                    .into()
                })
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.handle_insert_at_mention_trigger(window, cx);
                }))
                .child("@ File")
                .into_any_element()
        };

        let mut toolbar_row = div().w_full().flex().items_center().gap(px(8.0));
        if self.state.new_session_draft.is_none()
            && let Some(sess) = self.state.active_session()
        {
            let is_handoff = active_agent != sess.agent_type;
            let agent_open = editable && self.state.agent_picker_open;
            let agent_label = active_agent.display_name().to_string();
            let agent_chip: AnyElement = if editable {
                div()
                    .id("composer-agent-picker-btn")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if agent_open || is_handoff {
                        rgb(0xf59e0b)
                    } else {
                        rgb(0x3f3f46)
                    })
                    .bg(if agent_open {
                        rgb_alpha(0xd97706, 0x33)
                    } else if is_handoff {
                        rgb_alpha(0xd97706, 0x1c)
                    } else {
                        rgb(0x18181b)
                    })
                    .hover(move |style| {
                        style.bg(if agent_open {
                            rgb_alpha(0xd97706, 0x44)
                        } else {
                            rgb(0x27272a)
                        })
                    })
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if agent_open || is_handoff {
                        rgb(0xfde68a)
                    } else {
                        rgb(0xd4d4d8)
                    })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_toggle_agent_picker(cx);
                    }))
                    .child(format!("Agent: {agent_label} ▾"))
                    .into_any_element()
            } else {
                div()
                    .id("composer-agent-picker-btn-disabled")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(0x27272a))
                    .bg(rgb(0x141417))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x52525b))
                    .child(format!("Agent: {agent_label} ▾"))
                    .into_any_element()
            };
            toolbar_row = toolbar_row.child(agent_chip);
        }
        toolbar_row = toolbar_row
            .child(model_chip)
            .child(skill_btn)
            .child(file_btn)
            .child(mention_btn)
            .child(attach_btn);

        let attach_send_enabled = composer_attach_send_enabled(
            eligibility,
            !attach_disabled,
            self.state.workflows.offline_unavailable,
            self.wf_attach_submit_in_flight || self.state.workflows.action_pending,
        );
        let send_btn_enabled = || {
            div()
                .id("composer-send-btn")
                .h(px(40.0))
                .px(px(14.0))
                .rounded(px(8.0))
                .bg(rgb(0x2563eb))
                .hover(|style| style.bg(rgb(0x1d4ed8)))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xffffff))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.handle_submit_from_button(window, cx);
                }))
                .child("Gửi")
        };
        let send_btn_disabled = || {
            div()
                .id("composer-send-btn-disabled")
                .h(px(40.0))
                .px(px(14.0))
                .rounded(px(8.0))
                .bg(rgb(0x27272a))
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0x71717a))
                .child("Gửi")
        };
        let stop_btn = || {
            div()
                .id("composer-stop-btn")
                .h(px(40.0))
                .px(px(14.0))
                .rounded(px(8.0))
                .bg(rgb(0xdc2626))
                .hover(|style| style.bg(rgb(0xb91c1c)))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xffffff))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_cancel_active_turn(cx);
                }))
                .child("Dừng")
        };

        let action_btn: AnyElement = if eligibility == ComposerEligibility::QueueWhileBusy {
            let primary_btn: AnyElement = if has_attach {
                if attach_send_enabled {
                    send_btn_enabled().into_any_element()
                } else {
                    send_btn_disabled().into_any_element()
                }
            } else {
                div()
                    .id("composer-queue-btn")
                    .h(px(40.0))
                    .px(px(14.0))
                    .rounded(px(8.0))
                    .bg(rgb(0x2563eb))
                    .hover(|style| style.bg(rgb(0x1d4ed8)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xffffff))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.handle_submit_from_button(window, cx);
                    }))
                    .child("Xếp hàng")
                    .into_any_element()
            };
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .flex_shrink_0()
                .child(primary_btn)
                .child(stop_btn())
                .into_any_element()
        } else if active_local_turn {
            stop_btn().into_any_element()
        } else if eligibility == ComposerEligibility::Enabled
            && (!has_attach || attach_send_enabled)
        {
            send_btn_enabled().into_any_element()
        } else {
            send_btn_disabled().into_any_element()
        };

        let mut bar = div()
            .w_full()
            .flex_shrink_0()
            .px(px(16.0))
            .py(px(10.0))
            .border_t_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x0d0d10))
            .flex()
            .flex_col()
            .gap(px(6.0));

        if let Some(draft) = self.state.new_session_draft.as_ref()
            && (draft.branch_source.is_some()
                || draft.parent_session_id.is_some()
                || draft.group_id.is_some())
        {
            let (badge_text, detail_text, cancel_text, cancel_id) =
                if let Some(branch) = draft.branch_source.as_ref() {
                    (
                        "Rẽ nhánh",
                        format!(
                            "Từ \"{}\" (bước #{}, {} tin nhắn) — {}",
                            branch.session_title,
                            branch.step_index,
                            branch.snapshot_count,
                            branch.preview_snippet
                        ),
                        "Hủy rẽ nhánh",
                        "composer-cancel-branch-btn",
                    )
                } else if let Some(parent_title) = draft.parent_session_title.as_deref() {
                    (
                        "Phiên con",
                        format!("Phiên con của \"{parent_title}\""),
                        "Hủy phiên con",
                        "composer-cancel-subsession-btn",
                    )
                } else {
                    let group_label = draft.group_name.as_deref().unwrap_or("Nhóm");
                    (
                        "Nhóm",
                        format!("Tạo phiên mới trong nhóm \"{group_label}\""),
                        "Hủy",
                        "composer-cancel-grouped-draft-btn",
                    )
                };

            let mut cancel_btn = div()
                .id(cancel_id)
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(rgb(0x3f3f46))
                .text_xs()
                .font_weight(FontWeight::MEDIUM);
            if draft.submitting {
                cancel_btn = cancel_btn
                    .bg(rgb(0x18181b))
                    .text_color(rgb(0x52525b))
                    .child(cancel_text);
            } else {
                cancel_btn = cancel_btn
                    .bg(rgb(0x18181b))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_color(rgb(0xe4e4e7))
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
                    .border_color(rgb_alpha(0x06b6d4, 0x44))
                    .bg(rgb_alpha(0x06b6d4, 0x12))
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
                                    .border_color(rgb_alpha(0x06b6d4, 0x55))
                                    .bg(rgb_alpha(0x06b6d4, 0x20))
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x67e8f9))
                                    .child(badge_text),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(0xa5f3fc))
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
            bar = bar.child(ext_pills);
        }
        bar = bar.child(toolbar_row);
        if let Some(strip) = self.render_composer_attachment_strip(cx) {
            bar = bar.child(strip);
        }
        if self.state.workflows.attach.is_some() {
            bar = bar.child(self.render_composer_attach_chip(attach_disabled, cx));
        }
        bar = bar.child(
            div()
                .w_full()
                .flex()
                .items_end()
                .gap(px(8.0))
                .child(div().flex_1().min_w(px(0.0)).child(self.composer.clone()))
                .child(action_btn),
        );

        if let Some(hint) = composer_disabled_hint(&eligibility) {
            bar = bar.child(div().text_xs().text_color(rgb(0x71717a)).child(hint));
        }

        bar
    }

    fn render_message_item(
        &self,
        row_ix: usize,
        msg: &ChatMessage,
        now_ms: i64,
        view_entity: Entity<Self>,
    ) -> Div {
        let role_key = msg.role.trim().to_ascii_lowercase();
        let is_user = role_key == "user";
        let is_system = role_key == "system";
        let is_subagent_mode = matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. });
        let is_subagent_task_card = is_subagent_mode && is_system;

        let (bubble_bg, bubble_border, role_color) = if is_user {
            (rgb(0x172554), rgb(0x1e40af), rgb(0x93c5fd))
        } else if is_subagent_task_card {
            (rgb(0x101820), rgb_alpha(0x06b6d4, 0x55), rgb(0x67e8f9))
        } else if is_system {
            (rgb(0x111113), rgb(0x27272a), rgb(0x71717a))
        } else {
            (rgb(0x18181b), rgb(0x27272a), rgb(0xa1a1aa))
        };

        let rel_time = format_relative_time(msg.created_at_ms, now_ms);
        let role_label = if is_subagent_task_card {
            "Nhiệm vụ giao cho Subagent".to_string()
        } else {
            role_display_name(&msg.role).to_string()
        };
        let mut meta_left = div().flex().items_center().gap(px(8.0)).child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(role_color)
                .child(role_label),
        );
        if is_subagent_task_card {
            meta_left = meta_left.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb_alpha(0x06b6d4, 0x44))
                    .bg(rgb_alpha(0x06b6d4, 0x18))
                    .text_size(px(10.0))
                    .text_color(rgb(0xa5f3fc))
                    .child("Nhiệm vụ hệ thống"),
            );
        }
        let show_agent_badge = msg.agent_type.as_ref().is_some_and(|msg_agent| {
            self.state
                .active_session()
                .is_some_and(|sess| sess.is_multi_agent || *msg_agent != sess.agent_type)
        });
        if show_agent_badge && let Some(msg_agent) = &msg.agent_type {
            meta_left = meta_left.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb_alpha(0xf59e0b, 0x44))
                    .bg(rgb_alpha(0xf59e0b, 0x18))
                    .text_size(px(10.0))
                    .text_color(rgb(0xfde68a))
                    .child(msg_agent.display_name().to_string()),
            );
        }
        if !msg.model.trim().is_empty() {
            meta_left = meta_left.child(
                div()
                    .text_xs()
                    .text_color(rgb(0x71717a))
                    .child(msg.model.clone()),
            );
        }
        if msg.is_branch_context {
            meta_left = meta_left.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x27272a))
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child("Nhánh cha"),
            );
        }

        let source_session_id = self
            .state
            .selected_session_id
            .clone()
            .unwrap_or_else(|| msg.session_id.clone());
        let can_branch_workspace = !is_subagent_mode
            && self.state.active_session().is_some_and(|sess| {
                if sess.agent_type != AgentType::Antigravity || sess.is_multi_agent {
                    return false;
                }
                let ws = sess.workspace_path.trim();
                !ws.is_empty() && !ws.contains('\0') && Path::new(ws).is_dir()
            });
        let snapshot_count = if can_branch_workspace {
            self.state
                .messages_by_session
                .get(&source_session_id)
                .map(|msgs| {
                    msgs.iter()
                        .filter(|m| m.step_index <= msg.step_index)
                        .count()
                })
                .unwrap_or(0)
        } else {
            0
        };

        let mut meta_right = div().flex().items_center().gap(px(8.0)).flex_shrink_0();
        if !rel_time.is_empty() {
            meta_right =
                meta_right.child(div().text_xs().text_color(rgb(0x71717a)).child(rel_time));
        }
        if let Some(quote) = quote_from_chat_message(msg, &source_session_id) {
            let quote_entity = view_entity.clone();
            meta_right = meta_right.child(
                render_quote_action_chip(
                    SharedString::from(format!("msg-quote-btn-{row_ix}-{}", msg.id)),
                    "Trích dẫn",
                )
                .on_click(move |_event, window, cx| {
                    let q = quote.clone();
                    quote_entity.update(cx, |this, cx| {
                        this.handle_set_quote_reply(q, window, cx);
                    });
                }),
            );
        }
        if can_branch_workspace && snapshot_count > 0 {
            let branch_sid = source_session_id.clone();
            let branch_step = msg.step_index;
            let branch_preview = branch_preview_snippet(msg);
            let branch_entity = view_entity.clone();
            meta_right = meta_right.child(
                div()
                    .id(SharedString::from(format!(
                        "msg-branch-btn-{row_ix}-{}",
                        msg.id
                    )))
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb_alpha(0x06b6d4, 0x44))
                    .bg(rgb_alpha(0x06b6d4, 0x16))
                    .hover(|style| style.bg(rgb_alpha(0x06b6d4, 0x2e)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x67e8f9))
                    .on_click(move |_event, window, cx| {
                        let sid = branch_sid.clone();
                        let preview = branch_preview.clone();
                        branch_entity.update(cx, |this, cx| {
                            this.handle_begin_branch_session_draft(
                                sid,
                                branch_step,
                                preview,
                                snapshot_count,
                                window,
                                cx,
                            );
                        });
                    })
                    .child("Rẽ nhánh"),
            );
        }
        if self.state.voice.can_speak_message(msg) {
            let msg_key = if msg.id.trim().is_empty() {
                format!("{row_ix}-{}", msg.step_index)
            } else {
                msg.id.clone()
            };
            meta_right = meta_right.child(self.render_message_speak_button(
                row_ix,
                msg_key,
                msg.content.clone(),
                view_entity.clone(),
            ));
        }

        let meta_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .w_full()
            .child(meta_left)
            .child(meta_right);

        let mut bubble = div()
            .w_full()
            .max_w(px(if is_user { 720.0 } else { 860.0 }))
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(bubble_border)
            .bg(bubble_bg)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(meta_row);

        if !msg.attachments.is_empty() {
            let ws_path = find_session_workspace_path(&self.state, &source_session_id);
            bubble = bubble.child(self.render_message_attachments(
                &msg.attachments,
                ws_path.as_deref(),
                &view_entity,
            ));
        }

        if !msg.thinking.trim().is_empty() {
            bubble = bubble.child(self.render_message_thinking(row_ix, msg, view_entity.clone()));
        }

        if !msg.content.trim().is_empty() {
            bubble = bubble.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_sm()
                    .text_color(if is_system && !is_subagent_task_card {
                        rgb(0xa1a1aa)
                    } else {
                        rgb(0xf4f4f5)
                    })
                    .child(msg.content.clone()),
            );
        }

        if !msg.tool_name.trim().is_empty() {
            bubble = bubble.child(self.render_message_tool(row_ix, msg, view_entity));
        }

        div()
            .w_full()
            .flex()
            .when(is_user, |el| el.justify_end())
            .child(bubble)
    }

    fn render_message_thinking(
        &self,
        row_ix: usize,
        msg: &ChatMessage,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let expanded = self.state.is_thinking_expanded(&msg.id);
        let msg_id = msg.id.clone();
        let header_text = if expanded {
            "Thinking ▾".to_string()
        } else {
            format!(
                "Thinking ▸ {}",
                truncate_chars(&msg.thinking, THINKING_PREVIEW_MAX_CHARS)
            )
        };

        let mut box_el = div()
            .id(SharedString::from(format!("think-{row_ix}-{}", msg.id)))
            .w_full()
            .p(px(8.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x111113))
            .hover(|style| style.bg(rgb(0x1f1f23)))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_click(move |_event, _window, cx| {
                let id = msg_id.clone();
                view_entity.update(cx, |this, cx| {
                    this.handle_toggle_thinking(row_ix, &id, cx);
                });
            })
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child(header_text),
            );

        if expanded {
            box_el = box_el.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_xs()
                    .text_color(rgb(0xd4d4d8))
                    .child(msg.thinking.clone()),
            );
        }
        box_el
    }

    fn render_message_tool(
        &self,
        row_ix: usize,
        msg: &ChatMessage,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let expanded = self.state.is_tool_expanded(&msg.id);
        let msg_id = msg.id.clone();
        let summary = tool_summary_text(&msg.tool_name, &msg.tool_args);
        let indicator = if expanded { "▾" } else { "▸" };
        let tool_quote = quote_from_tool_output(msg, &msg.session_id);
        let quote_entity = view_entity.clone();

        let mut header_right = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if let Some(quote) = tool_quote {
            header_right = header_right.child(
                render_quote_action_chip(
                    SharedString::from(format!("tool-quote-btn-{row_ix}-{}", msg.id)),
                    "Trích dẫn",
                )
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_event, window, cx| {
                    cx.stop_propagation();
                    let q = quote.clone();
                    quote_entity.update(cx, |this, cx| {
                        this.handle_set_quote_reply(q, window, cx);
                    });
                }),
            );
        }
        header_right = header_right.child(
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(0x71717a))
                .child(indicator),
        );

        let mut tool_card = div()
            .id(SharedString::from(format!("tool-{row_ix}-{}", msg.id)))
            .w_full()
            .p(px(8.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x111113))
            .hover(|style| style.bg(rgb(0x1f1f23)))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_click(move |_event, _window, cx| {
                let id = msg_id.clone();
                view_entity.update(cx, |this, cx| {
                    this.handle_toggle_tool(row_ix, &id, cx);
                });
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x93c5fd))
                            .child(summary),
                    )
                    .child(header_right),
            );

        if expanded {
            let args_text = if msg.tool_args.trim().is_empty() {
                "(không có đối số)".to_string()
            } else {
                msg.tool_args.clone()
            };
            tool_card = tool_card.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .p(px(8.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x09090b))
                    .border_1()
                    .border_color(rgb(0x27272a))
                    .text_xs()
                    .text_color(rgb(0xd4d4d8))
                    .child(args_text),
            );
        }
        tool_card
    }

    fn render_active_modal(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let (backdrop_id, dialog): (&'static str, Stateful<Div>) = match &self.state.active_modal {
            ActiveModal::None => return None,
            ActiveModal::Spotlight => ("spotlight-backdrop", self.render_spotlight_modal(cx)),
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
            ActiveModal::RemoteAccess => (
                "remote-access-backdrop",
                self.render_remote_access_modal(cx),
            ),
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
        };

        Some(
            div()
                .id(backdrop_id)
                .absolute()
                .inset_0()
                .bg(rgb_alpha(0x000000, 0xaa))
                .flex()
                .items_center()
                .justify_center()
                .p(px(20.0))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_active_modal(window, cx);
                }))
                .child(
                    dialog
                        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_event, _window, cx| {
                            cx.stop_propagation();
                        }),
                ),
        )
    }

    /// Independent image-lightbox overlay (backdrop + dialog), rendered above
    /// `active_modal` / inline run editors. Dismissal never touches `active_modal`.
    fn render_image_lightbox_overlay(
        &self,
        lightbox: &ImageLightboxState,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id("image-lightbox-backdrop")
            .absolute()
            .inset_0()
            .bg(rgb_alpha(0x000000, 0xaa))
            .flex()
            .items_center()
            .justify_center()
            .p(px(20.0))
            .on_click(cx.listener(|this, _event, window, cx| {
                this.close_image_lightbox(window, cx);
            }))
            .child(
                self.render_image_lightbox_modal(&lightbox.path, &lightbox.name, cx)
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(|_event, _window, cx| {
                        cx.stop_propagation();
                    }),
            )
    }

    /// Fullscreen-ish image lightbox dialog (max 1100×760, `ObjectFit::Contain`).
    fn render_image_lightbox_modal(
        &self,
        path: &Path,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let path_buf = path.to_path_buf();
        let name_string = name.to_string();
        div()
            .id("image-lightbox-dialog")
            .w(px(1100.0))
            .max_w(px(1100.0))
            .h(px(760.0))
            .max_h(px(760.0))
            .rounded(px(12.0))
            .bg(rgb(0x09090b))
            .border_1()
            .border_color(rgb(0x3f3f46))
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
                    .border_color(rgb(0x27272a))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xf4f4f5))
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
                            .border_color(rgb(0x3f3f46))
                            .bg(rgb(0x18181b))
                            .hover(|style| style.bg(rgb(0x27272a)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.close_image_lightbox(window, cx);
                            }))
                            .child("Đóng"),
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

    fn render_spotlight_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut top = div()
            .p(px(12.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.spotlight_input.clone()),
                    )
                    .child(
                        div()
                            .id("spotlight-close-btn")
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(rgb(0x3f3f46))
                            .bg(rgb(0x18181b))
                            .hover(|style| style.bg(rgb(0x27272a)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.close_active_modal(window, cx);
                            }))
                            .child("Esc"),
                    ),
            );

        if let Some(err) = self.state.metadata_error.as_deref() {
            top = top.child(metadata_error_banner(err));
        }

        let mut results_box = div()
            .id("spotlight-results-scroll")
            .flex_1()
            .min_h(px(140.0))
            .max_h(px(420.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.spotlight_scroll)
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(3.0));

        if self.state.spotlight.rows.is_empty() {
            results_box = results_box.child(
                div()
                    .w_full()
                    .py(px(24.0))
                    .flex()
                    .justify_center()
                    .text_sm()
                    .text_color(rgb(0x71717a))
                    .child("Không tìm thấy kết quả phù hợp."),
            );
        } else {
            for (ix, row) in self.state.spotlight.rows.iter().enumerate() {
                match row {
                    SpotlightRow::SectionHeader(title) => {
                        results_box = results_box.child(
                            div()
                                .w_full()
                                .px(px(8.0))
                                .pt(px(if ix == 0 { 2.0 } else { 8.0 }))
                                .pb(px(3.0))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0x71717a))
                                .child(title.clone()),
                        );
                    }
                    SpotlightRow::Item(item) => {
                        let is_selected = self.state.spotlight.selected_row_index == Some(ix);
                        let (kind_tag, kind_color) = spotlight_kind_badge(&item.kind);
                        let item_to_run = item.clone();

                        let mut left = div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(rgb_alpha(kind_color, 0x55))
                                    .bg(rgb_alpha(kind_color, 0x1f))
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(kind_color))
                                    .child(kind_tag),
                            );

                        if let SpotlightItemKind::Label { color, .. } = &item.kind {
                            left = left.child(
                                div()
                                    .w(px(8.0))
                                    .h(px(8.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(rgb(label_color_rgb(color))),
                            );
                        }

                        left = left.child(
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
                                        .text_color(if is_selected {
                                            rgb(0xffffff)
                                        } else {
                                            rgb(0xf4f4f5)
                                        })
                                        .child(item.title.clone()),
                                )
                                .when(!item.subtitle.trim().is_empty(), |el| {
                                    el.child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(rgb(0xa1a1aa))
                                            .child(item.subtitle.clone()),
                                    )
                                }),
                        );

                        let mut right = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
                        if let SpotlightItemKind::Session {
                            session_id,
                            is_pinned,
                            status,
                            lifecycle_state,
                            label_ids,
                        } = &item.kind
                        {
                            let mut seen_lbls = HashSet::new();
                            for lid in label_ids
                                .iter()
                                .filter(|id| seen_lbls.insert(id.as_str()))
                                .take(2)
                            {
                                if let Some(lbl) = self.labels_by_id.get(lid.as_str()) {
                                    let c = label_color_rgb(&lbl.color);
                                    right = right.child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(999.0))
                                            .border_1()
                                            .border_color(rgb_alpha(c, 0x55))
                                            .bg(rgb_alpha(c, 0x20))
                                            .text_size(px(10.0))
                                            .text_color(rgb(0xe4e4e7))
                                            .child(lbl.name.clone()),
                                    );
                                }
                            }

                            if *lifecycle_state != SessionLifecycleState::Active {
                                right = right.child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(rgb(0x27272a))
                                        .text_size(px(10.0))
                                        .text_color(rgb(0xa1a1aa))
                                        .child(lifecycle_label(*lifecycle_state)),
                                );
                            }

                            let (status_text, status_color) = status_badge_meta(status);
                            right = right.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(999.0))
                                    .border_1()
                                    .border_color(rgb_alpha(status_color, 0x55))
                                    .bg(rgb_alpha(status_color, 0x22))
                                    .text_size(px(10.0))
                                    .text_color(rgb(status_color))
                                    .child(status_text),
                            );

                            let pin_sid = session_id.clone();
                            let next_pinned = !*is_pinned;
                            right = right.child(
                                div()
                                    .id(("spotlight-pin-btn", ix))
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(if *is_pinned {
                                        rgb_alpha(0xf59e0b, 0x66)
                                    } else {
                                        rgb(0x3f3f46)
                                    })
                                    .bg(if *is_pinned {
                                        rgb_alpha(0xf59e0b, 0x24)
                                    } else {
                                        rgb(0x18181b)
                                    })
                                    .hover(|style| style.bg(rgb(0x3f3f46)))
                                    .cursor_pointer()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if *is_pinned {
                                        rgb(0xfcd34d)
                                    } else {
                                        rgb(0xd4d4d8)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _event, window, cx| {
                                        cx.stop_propagation();
                                        this.toggle_pin_from_spotlight(
                                            pin_sid.clone(),
                                            next_pinned,
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(if *is_pinned { "Bỏ ghim" } else { "Ghim" }),
                            );
                        }

                        results_box = results_box.child(
                            div()
                                .id(("spotlight-row", ix))
                                .w_full()
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(if is_selected {
                                    rgb(0x3b82f6)
                                } else {
                                    rgb(0x111113)
                                })
                                .bg(if is_selected {
                                    rgb(0x1e293b)
                                } else {
                                    rgb(0x111113)
                                })
                                .hover(move |style| {
                                    style.bg(if is_selected {
                                        rgb(0x1e293b)
                                    } else {
                                        rgb(0x1f1f23)
                                    })
                                })
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    this.execute_spotlight_item(item_to_run.clone(), window, cx);
                                }))
                                .child(left)
                                .child(right),
                        );
                    }
                }
            }
        }

        let footer = div()
            .px(px(12.0))
            .py(px(7.0))
            .border_t_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x0d0d10))
            .text_xs()
            .text_color(rgb(0x71717a))
            .child("↑/↓ Di chuyển · Enter Chọn · Esc Đóng · Gõ không dấu để tìm tiếng Việt");

        div()
            .id("spotlight-modal")
            .w(px(620.0))
            .max_w_full()
            .max_h(px(560.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x111113))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(top)
            .child(results_box)
            .child(footer)
    }

    fn render_label_manager_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let is_editing = self.state.label_form.editing_label_id.is_some();
        let submitting = self.state.label_form.submitting || self.state.metadata_pending;
        let selected_color = self.state.label_form.color.as_deref();
        let usage_counts = label_usage_counts(&self.state);

        let header = div()
            .px(px(14.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xf4f4f5))
                    .child("Quản lý nhãn"),
            )
            .child(
                div()
                    .id("label-manager-close-btn")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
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
                .bg(rgb(0x27272a))
                .text_color(rgb(0x71717a))
                .child("Đang lưu...");
        } else {
            submit_btn = submit_btn
                .bg(rgb(0x2563eb))
                .hover(|style| style.bg(rgb(0x1d4ed8)))
                .cursor_pointer()
                .text_color(rgb(0xffffff))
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
                    .bg(rgb(0x27272a))
                    .hover(|style| style.bg(rgb(0x3f3f46)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xe4e4e7))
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
                        rgb(0x3b82f6)
                    } else {
                        rgb(0x3f3f46)
                    })
                    .bg(if auto_selected {
                        rgb_alpha(0x2563eb, 0x33)
                    } else {
                        rgb(0x18181b)
                    })
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(if auto_selected {
                        rgb(0xbfdbfe)
                    } else {
                        rgb(0xa1a1aa)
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
                        rgb(0xffffff)
                    } else {
                        rgb(0x27272a)
                    })
                    .bg(rgb(color_rgb))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xffffff))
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
            .border_color(rgb(0x27272a))
            .bg(rgb(0x0d0d10))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xa1a1aa))
                    .child(if is_editing {
                        "Chỉnh sửa nhãn"
                    } else {
                        "Tạo nhãn mới"
                    }),
            )
            .child(input_row)
            .child(color_row);

        if let Some(err) = self.state.metadata_error.as_deref() {
            form_box = form_box.child(metadata_error_banner(err));
        }

        let mut list_box = div()
            .id("label-manager-scroll")
            .flex_1()
            .min_h(px(120.0))
            .max_h(px(340.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.label_manager_scroll)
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
                                .bg(rgb(0xdc2626))
                                .hover(|style| style.bg(rgb(0xb91c1c)))
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xffffff))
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
                                .bg(rgb(0x27272a))
                                .hover(|style| style.bg(rgb(0x3f3f46)))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(0xe4e4e7))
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
                                .bg(rgb(0x27272a))
                                .hover(|style| style.bg(rgb(0x3f3f46)))
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xe4e4e7))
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
                                .bg(rgb(0x2a1215))
                                .hover(|style| style.bg(rgb(0x7f1d1d)))
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xfca5a5))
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
                            rgb(0x3b82f6)
                        } else {
                            rgb(0x27272a)
                        })
                        .bg(rgb(0x18181b))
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
                                        .text_color(rgb(0xf4f4f5))
                                        .child(label.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(px(999.0))
                                        .bg(rgb(0x27272a))
                                        .text_xs()
                                        .text_color(rgb(0xa1a1aa))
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
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x111113))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(form_box)
            .child(list_box)
    }

    fn render_group_manager_modal(
        &self,
        project_id: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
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
            .border_color(rgb(0x27272a))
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
                    .text_color(rgb(0xf4f4f5))
                    .child(format!("Quản lý nhóm · {project_name}")),
            )
            .child(
                div()
                    .id("group-manager-close-btn")
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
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
                .bg(rgb(0x27272a))
                .text_color(rgb(0x71717a))
                .child("Đang lưu...");
        } else {
            submit_btn = submit_btn
                .bg(rgb(0x2563eb))
                .hover(|style| style.bg(rgb(0x1d4ed8)))
                .cursor_pointer()
                .text_color(rgb(0xffffff))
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
                .bg(rgb(0x27272a))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if submitting {
                    rgb(0x71717a)
                } else {
                    rgb(0xe4e4e7)
                });
            if !submitting {
                cancel_btn = cancel_btn
                    .hover(|style| style.bg(rgb(0x3f3f46)))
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
            .border_color(rgb(0x27272a))
            .bg(rgb(0x111113))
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
                    .text_color(rgb(0x71717a))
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
                        rgb_alpha(0x06b6d4, 0x70)
                    } else {
                        rgb(0x18181b)
                    })
                    .bg(if checked {
                        rgb_alpha(0x06b6d4, 0x1c)
                    } else {
                        rgb(0x18181b)
                    })
                    .when(submitting, |el| el.opacity(0.6))
                    .when(!submitting, |el| {
                        el.hover(move |style| {
                            style.bg(if checked {
                                rgb_alpha(0x06b6d4, 0x2b)
                            } else {
                                rgb(0x27272a)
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
                                        rgb(0x67e8f9)
                                    } else {
                                        rgb(0x52525b)
                                    })
                                    .child(if checked { "[✓]" } else { "[ ]" }),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(0xe4e4e7))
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
                            .bg(rgb(0x27272a))
                            .text_size(px(10.0))
                            .text_color(rgb(0xa1a1aa))
                            .child(format!("Nhóm: {}", truncate_chars(&other_name, 14))),
                    );
                }
                members_box = members_box.child(row);
            }
        }

        let mut form_box = div()
            .p(px(12.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x0d0d10))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xa1a1aa))
                    .child(if is_editing {
                        "Chỉnh sửa nhóm"
                    } else {
                        "Tạo nhóm mới"
                    }),
            )
            .child(input_row)
            .child(div().text_xs().text_color(rgb(0xa1a1aa)).child(format!(
                "Thành viên nhóm ({} phiên gốc được chọn):",
                self.state.group_form.member_session_ids.len()
            )))
            .child(members_box);

        if let Some(err) = self.state.metadata_error.as_deref() {
            form_box = form_box.child(metadata_error_banner(err));
        }

        let mut list_box = div()
            .id("group-manager-scroll")
            .flex_1()
            .min_h(px(100.0))
            .max_h(px(240.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.group_manager_scroll)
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
                        confirm_btn = confirm_btn.bg(rgb(0x27272a)).text_color(rgb(0x71717a));
                    } else {
                        confirm_btn = confirm_btn
                            .bg(rgb(0xdc2626))
                            .hover(|style| style.bg(rgb(0xb91c1c)))
                            .cursor_pointer()
                            .text_color(rgb(0xffffff))
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.confirm_delete_group(del_id.clone(), window, cx);
                            }));
                    }

                    let mut cancel_btn = div()
                        .id(("group-delete-cancel", idx))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(rgb(0x27272a))
                        .text_xs()
                        .text_color(if submitting {
                            rgb(0x71717a)
                        } else {
                            rgb(0xe4e4e7)
                        });
                    if !submitting {
                        cancel_btn = cancel_btn
                            .hover(|style| style.bg(rgb(0x3f3f46)))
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
                        .bg(rgb(0x27272a))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if submitting {
                            rgb(0x71717a)
                        } else {
                            rgb(0xe4e4e7)
                        });
                    if !submitting {
                        edit_btn = edit_btn
                            .hover(|style| style.bg(rgb(0x3f3f46)))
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
                        delete_btn = delete_btn.bg(rgb(0x27272a)).text_color(rgb(0x71717a));
                    } else {
                        delete_btn = delete_btn
                            .bg(rgb(0x2a1215))
                            .hover(|style| style.bg(rgb(0x7f1d1d)))
                            .cursor_pointer()
                            .text_color(rgb(0xfca5a5))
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
                            rgb(0x06b6d4)
                        } else {
                            rgb(0x27272a)
                        })
                        .bg(rgb(0x18181b))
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
                                        .bg(rgb(0x06b6d4)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0xf4f4f5))
                                        .child(grp.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(px(999.0))
                                        .bg(rgb(0x27272a))
                                        .text_xs()
                                        .text_color(rgb(0xa1a1aa))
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
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x111113))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(form_box)
            .child(list_box)
    }

    fn render_attach_parent_modal(
        &self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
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
            .border_color(rgb(0x27272a))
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
                            .text_color(rgb(0xf4f4f5))
                            .child("Gắn làm phiên con của"),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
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
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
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
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x111113))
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
                    .border_color(rgb(0x78350f))
                    .bg(rgb(0x271c0c))
                    .text_xs()
                    .text_color(rgb(0xfcd34d))
                    .child("Phiên này đang có phiên con nên không thể gắn làm phiên con (chỉ hỗ trợ tối đa 1 cấp)."),
            );
        }

        if let Some(err) = self.state.metadata_error.as_deref() {
            modal = modal.child(metadata_error_banner(err).mx(px(12.0)).mt(px(10.0)));
        }

        let mut list_box = div()
            .id("attach-parent-scroll")
            .flex_1()
            .min_h(px(120.0))
            .max_h(px(380.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.attach_parent_scroll)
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
                    .border_color(rgb(0x27272a))
                    .bg(if disabled {
                        rgb(0x141417)
                    } else {
                        rgb(0x18181b)
                    })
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
                                        rgb(0x71717a)
                                    } else {
                                        rgb(0xf4f4f5)
                                    })
                                    .child(candidate_title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(0x71717a))
                                    .child(subtitle),
                            ),
                    );

                if let Some(grp) = group_pill {
                    row = row.child(render_group_pill(&grp.name));
                }

                if !disabled {
                    let target_cid = session_id.to_string();
                    let target_pid = candidate.id.clone();
                    row = row
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(0x27272a)))
                        .on_click(cx.listener(move |this, _event, window, cx| {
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

        modal.child(list_box)
    }

    fn render_move_project_modal(&self, session_id: &str, cx: &mut Context<Self>) -> Stateful<Div> {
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
            .border_color(rgb(0x27272a))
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
                            .text_color(rgb(0xf4f4f5))
                            .child("Đổi dự án cho phiên"),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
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
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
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
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x111113))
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
                    .border_color(rgb(0x78350f))
                    .bg(rgb(0x271c0c))
                    .text_xs()
                    .text_color(rgb(0xfcd34d))
                    .child(reason),
            );
        }
        if let Some(err) = self.state.metadata_error.as_deref() {
            modal = modal.child(metadata_error_banner(err).mx(px(12.0)).mt(px(10.0)));
        }

        let mut list_box = div()
            .id("move-project-scroll")
            .flex_1()
            .min_h(px(120.0))
            .max_h(px(360.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.move_project_scroll)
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
                        rgb(0x3b82f6)
                    } else {
                        rgb(0x27272a)
                    })
                    .bg(if disabled {
                        rgb(0x141417)
                    } else {
                        rgb(0x18181b)
                    })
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
                                        rgb(0x71717a)
                                    } else {
                                        rgb(0xf4f4f5)
                                    })
                                    .child(proj.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(0x71717a))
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
                            .bg(rgb_alpha(0x2563eb, 0x26))
                            .text_xs()
                            .text_color(rgb(0x93c5fd))
                            .child("Hiện tại"),
                    );
                } else if !dir_exists {
                    row = row.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0xf87171))
                            .child("Thiếu thư mục"),
                    );
                }

                if !disabled {
                    let target_sid = session_id.to_string();
                    let target_pid = proj.id.clone();
                    let target_ws = proj.path.clone();
                    row = row
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(0x27272a)))
                        .on_click(cx.listener(move |this, _event, window, cx| {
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

        modal.child(list_box)
    }

    fn render_delete_session_confirm_modal(
        &self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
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
            .border_color(rgb(0x27272a))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xf4f4f5))
                    .child("Xác nhận xóa phiên"),
            )
            .child(
                div()
                    .id("delete-session-close-btn")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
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
                    .text_color(rgb(0xf4f4f5))
                    .child(format!("Ẩn phiên \"{session_title}\"?")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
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
                    .border_color(rgb_alpha(0x06b6d4, 0x44))
                    .bg(rgb_alpha(0x06b6d4, 0x14))
                    .text_xs()
                    .text_color(rgb(0xa5f3fc))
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
                    .border_color(rgb(0x78350f))
                    .bg(rgb(0x271c0c))
                    .text_xs()
                    .text_color(rgb(0xfcd34d))
                    .child(if in_workflow {
                        "Phiên đang gắn với workflow chưa kết thúc — hãy hoàn tất hoặc hủy workflow trước khi xóa."
                    } else {
                        "Phiên đang chạy hoặc chờ duyệt — hãy dừng phiên trước khi xóa."
                    }),
            );
        }

        if let Some(err) = self.state.metadata_error.as_deref() {
            body = body.child(metadata_error_banner(err));
        }

        let mut confirm_btn = div()
            .id("delete-session-confirm-btn")
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD);
        if confirm_disabled {
            confirm_btn = confirm_btn
                .bg(rgb(0x27272a))
                .text_color(rgb(0x71717a))
                .child(if self.state.metadata_pending {
                    "Đang xóa..."
                } else {
                    "Xóa phiên"
                });
        } else {
            let sid = session_id.to_string();
            confirm_btn = confirm_btn
                .bg(rgb(0xdc2626))
                .hover(|style| style.bg(rgb(0xb91c1c)))
                .cursor_pointer()
                .text_color(rgb(0xffffff))
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.confirm_delete_session(sid.clone(), window, cx);
                }))
                .child("Xóa phiên");
        }

        let footer = div()
            .px(px(14.0))
            .py(px(10.0))
            .border_t_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x0d0d10))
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
                    .bg(rgb(0x27272a))
                    .hover(|style| style.bg(rgb(0x3f3f46)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xe4e4e7))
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
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x111113))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(body)
            .child(footer)
    }
}

/// Minimal hover tooltip label for composer toolbar buttons.
struct ComposerToolbarTooltip {
    text: SharedString,
}

impl Render for ComposerToolbarTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x1f1f23))
            .text_xs()
            .text_color(rgb(0xe4e4e7))
            .child(self.text.clone())
    }
}

impl Render for AgentDeskView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now_ms = now_epoch_ms();

        let mut root = div()
            .relative()
            .flex()
            .flex_row()
            .size_full()
            .bg(rgb(0x09090b))
            .text_color(rgb(0xf4f4f5))
            .key_context("AgentDesk")
            .track_focus(self.focus_handle())
            .on_key_down(cx.listener(Self::on_root_key_down))
            .on_mouse_move(cx.listener(Self::on_root_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
            .on_action(cx.listener(|this, _: &ReloadWorkspace, _, cx| this.reload(cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(cx.listener(|this, _: &ToggleSpotlight, window, cx| {
                this.toggle_spotlight_modal(window, cx);
            }))
            .on_action(|_: &CloseWindow, window, _| window.remove_window());

        if !self.state.sidebar_collapsed {
            root = root.child(self.render_sidebar(cx));
        }

        let is_split_active = !matches!(
            self.state.chat_view_mode,
            ChatViewMode::Workflows | ChatViewMode::PullRequests | ChatViewMode::Extensions
        ) && self.state.new_session_draft.is_none()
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
        } else if is_split_active {
            self.render_split_workspace_grid(now_ms, cx)
        } else {
            self.render_chat(now_ms, cx).into_any_element()
        };
        if matches!(
            self.state.chat_view_mode,
            ChatViewMode::Workflows | ChatViewMode::PullRequests | ChatViewMode::Extensions
        ) || is_split_active
            || self.state.new_session_draft.is_some()
        {
            if let Some(strip) = self.render_voice_status_strip(true, cx) {
                let col3_wrapped = div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(strip)
                    .child(col3);
                root = root
                    .child(self.render_inbox(now_ms, cx))
                    .child(col3_wrapped);
            } else {
                root = root.child(self.render_inbox(now_ms, cx)).child(col3);
            }
        } else {
            root = root.child(self.render_inbox(now_ms, cx)).child(col3);
        }

        if let Some(modal) = self.render_active_modal(cx) {
            root = root.child(modal);
        }

        // The image lightbox is an independent overlay rendered above any
        // modal / inline run editor.
        if let Some(lightbox) = self.state.image_lightbox.clone() {
            root = root.child(self.render_image_lightbox_overlay(&lightbox, cx));
        }

        root
    }
}

fn should_show_external_running_notice(
    state: &WorkspaceState,
    active_session: Option<&Session>,
) -> bool {
    active_session.is_some_and(|sess| {
        state.composer_eligibility() == ComposerEligibility::Enabled
            && state.has_external_running_status(sess)
    })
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
    fn status_badge_meta_returns_vietnamese_labels_and_distinct_colors() {
        let cases = [
            (SessionStatus::Running, "Đang chạy"),
            (SessionStatus::WaitingPermission, "Cần duyệt"),
            (SessionStatus::Idle, "Sẵn sàng"),
            (SessionStatus::Error, "Lỗi"),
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
    fn lifecycle_label_returns_all_four_vietnamese_labels() {
        assert_eq!(lifecycle_label(SessionLifecycleState::Active), "Đang làm");
        assert_eq!(lifecycle_label(SessionLifecycleState::OnHold), "Tạm dừng");
        assert_eq!(lifecycle_label(SessionLifecycleState::Complete), "Hoàn tất");
        assert_eq!(lifecycle_label(SessionLifecycleState::Dropped), "Đã hủy");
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

        assert_eq!(role_display_name("USER"), "Bạn");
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
            ToggleSpotlight::name_for_type(),
        ];
        let unique: HashSet<&str> = names.into_iter().collect();
        assert_eq!(unique.len(), 5);
        for name in names {
            assert!(
                name.starts_with("agent_desk::"),
                "unexpected action namespace in {name}"
            );
        }
    }

    #[test]
    fn chat_empty_state_text_distinguishes_message_load_errors() {
        assert_eq!(chat_empty_state_text(None), "Phiên này chưa có tin nhắn.");
        assert_eq!(
            chat_empty_state_text(Some("Không thể tải workspace: SQLite error: corrupt")),
            "Phiên này chưa có tin nhắn."
        );
        assert_eq!(
            chat_empty_state_text(Some(
                "Không thể tải tin nhắn: SQLite error: database is malformed"
            )),
            "Không thể tải lịch sử tin nhắn."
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
    fn composer_placeholder_for_eligibility_returns_expected_vietnamese_prompts() {
        use crate::state::ComposerEligibility;

        assert_eq!(
            composer_placeholder_for_eligibility(&ComposerEligibility::Enabled),
            "Nhập tin nhắn cho Antigravity... (Enter gửi, Shift+Enter xuống dòng)"
        );
        assert_eq!(
            composer_placeholder_for_eligibility(&ComposerEligibility::QueueWhileBusy),
            "Phiên đang chạy — nhập tin nhắn để xếp hàng chờ gửi tiếp..."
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
    fn external_running_notice_only_shows_when_composer_is_enabled() {
        use agent_desk_core::models::{AgentType, WorkspaceSnapshot};

        let make_running =
            |id: &str, agent_type: AgentType, is_multi_agent: bool, ws: &str| Session {
                id: id.into(),
                agent_type,
                status: SessionStatus::Running,
                is_multi_agent,
                workspace_path: ws.into(),
                ..Default::default()
            };

        // Eligible Antigravity externally running session -> show notice.
        let eligible = make_running("s-agy", AgentType::Antigravity, false, "/tmp/repo");
        let state_eligible = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![eligible],
            ..Default::default()
        });
        assert!(should_show_external_running_notice(
            &state_eligible,
            state_eligible.active_session()
        ));

        // Externally running unsupported-agent session (DisabledNonAntigravity) -> hide notice.
        let non_agy = make_running(
            "s-other",
            AgentType::Other("unknown".into()),
            false,
            "/tmp/repo",
        );
        let state_non_agy = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![non_agy],
            ..Default::default()
        });
        assert!(!should_show_external_running_notice(
            &state_non_agy,
            state_non_agy.active_session()
        ));

        // Externally running multi-agent Antigravity session is now editable -> show notice.
        let multi = make_running("s-multi", AgentType::Antigravity, true, "/tmp/repo");
        let state_multi = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![multi],
            ..Default::default()
        });
        assert!(should_show_external_running_notice(
            &state_multi,
            state_multi.active_session()
        ));

        // Externally running session without workspace path (DisabledNoWorkspacePath) -> hide notice.
        let no_ws = make_running("s-nows", AgentType::Antigravity, false, "");
        let state_no_ws = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![no_ws],
            ..Default::default()
        });
        assert!(!should_show_external_running_notice(
            &state_no_ws,
            state_no_ws.active_session()
        ));

        // Idle eligible session -> hide notice.
        let idle = Session {
            id: "s-idle".into(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            workspace_path: "/tmp/repo".into(),
            ..Default::default()
        };
        let state_idle = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![idle],
            ..Default::default()
        });
        assert!(!should_show_external_running_notice(
            &state_idle,
            state_idle.active_session()
        ));

        // Local active turn (QueueWhileBusy) -> hide external running notice.
        let mut state_busy = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![make_running(
                "s-local",
                AgentType::Antigravity,
                false,
                "/tmp/repo",
            )],
            ..Default::default()
        });
        state_busy.streaming_turns.insert(
            "s-local".into(),
            StreamingTurn {
                user_prompt: "hi".into(),
                assistant_text: String::new(),
                thinking_text: String::new(),
                activity: String::new(),
                started_at_ms: 1,
                attachments: Vec::new(),
            },
        );
        assert_eq!(
            state_busy.composer_eligibility(),
            ComposerEligibility::QueueWhileBusy
        );
        assert!(!should_show_external_running_notice(
            &state_busy,
            state_busy.active_session()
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
    fn diff_status_badge_meta_returns_expected_codes_and_colors() {
        use agent_desk_core::gitdiff::DiffFileStatus;

        assert_eq!(
            diff_status_badge_meta(&DiffFileStatus::Modified),
            ("M", 0xf59e0b)
        );
        assert_eq!(
            diff_status_badge_meta(&DiffFileStatus::Added),
            ("A", 0x22c55e)
        );
        assert_eq!(
            diff_status_badge_meta(&DiffFileStatus::Deleted),
            ("D", 0xef4444)
        );
        assert_eq!(
            diff_status_badge_meta(&DiffFileStatus::Renamed),
            ("R", 0x3b82f6)
        );
        assert_eq!(
            diff_status_badge_meta(&DiffFileStatus::Untracked),
            ("?", 0x94a3b8)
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
        // Never refresh when in Chat mode.
        assert!(!should_refresh_diff_after_acp_event(
            &ChatViewMode::Chat,
            Some("s1"),
            Some("s1"),
            Some("s1"),
        ));
        assert!(!should_refresh_diff_after_acp_event(
            &ChatViewMode::Chat,
            Some("s1"),
            Some("s2"),
            None,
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
    fn server_status_badge_model_formats_running_with_pin_and_open_modes() {
        let with_pin = server_status_badge_model(&ServerRuntimeStatus::Running {
            local_url: "http://localhost:7420".to_string(),
            bind_addr: "0.0.0.0:7420".to_string(),
            auth_enabled: true,
        });
        assert_eq!(
            with_pin,
            ServerStatusBadgeModel {
                is_running: true,
                primary_text: "http://localhost:7420".to_string(),
                badge_text: "PIN".to_string(),
            }
        );

        let open_mode = server_status_badge_model(&ServerRuntimeStatus::Running {
            local_url: "http://127.0.0.1:8899".to_string(),
            bind_addr: "127.0.0.1:8899".to_string(),
            auth_enabled: false,
        });
        assert_eq!(
            open_mode,
            ServerStatusBadgeModel {
                is_running: true,
                primary_text: "http://127.0.0.1:8899".to_string(),
                badge_text: "Mở".to_string(),
            }
        );
    }

    #[test]
    fn server_status_badge_model_truncates_multibyte_error_safely_and_handles_blank() {
        let long_vn_error = "Không thể mở cổng 7420 vì địa chỉ đã được sử dụng\nbởi một tiến trình khác trên máy cục bộ";
        let failed =
            server_status_badge_model(&ServerRuntimeStatus::Failed(long_vn_error.to_string()));
        assert!(!failed.is_running);
        assert_eq!(failed.badge_text, "Lỗi");
        assert!(failed.primary_text.starts_with("Server tắt · "));
        assert!(failed.primary_text.ends_with('…'));
        assert!(!failed.primary_text.contains('\n'));
        assert!(!failed.primary_text.contains('\r'));
        let detail = failed
            .primary_text
            .strip_prefix("Server tắt · ")
            .expect("prefix present");
        assert_eq!(detail.chars().count(), SERVER_ERROR_MAX_CHARS + 1);

        for blank in ["", "   \n\t  "] {
            let empty_failed =
                server_status_badge_model(&ServerRuntimeStatus::Failed(blank.to_string()));
            assert_eq!(
                empty_failed,
                ServerStatusBadgeModel {
                    is_running: false,
                    primary_text: "Server tắt".to_string(),
                    badge_text: "Lỗi".to_string(),
                }
            );
        }
    }

    #[test]
    fn server_footer_model_prefers_tailscale_lan_bonjour_local_regardless_of_order() {
        let running_pin = ServerRuntimeStatus::Running {
            local_url: "http://localhost:7420".to_string(),
            bind_addr: "0.0.0.0:7420".to_string(),
            auth_enabled: true,
        };
        let local = AccessEndpoint {
            kind: AccessUrlKind::Local,
            label: "Local".to_string(),
            url: "http://localhost:7420".to_string(),
        };
        let bonjour = AccessEndpoint {
            kind: AccessUrlKind::Bonjour,
            label: "Bonjour".to_string(),
            url: "http://macbook.local:7420".to_string(),
        };
        let lan = AccessEndpoint {
            kind: AccessUrlKind::Lan,
            label: "LAN".to_string(),
            url: "http://192.168.1.20:7420".to_string(),
        };
        let tailscale = AccessEndpoint {
            kind: AccessUrlKind::Tailscale,
            label: "Tailscale".to_string(),
            url: "http://100.64.0.9:7420".to_string(),
        };
        let tunnel = AccessEndpoint {
            kind: AccessUrlKind::Tunnel,
            label: "Tunnel (ngrok)".to_string(),
            url: "https://demo.ngrok-free.app".to_string(),
        };

        // Tunnel wins over Tailscale when present.
        let with_tunnel = server_footer_model(
            &running_pin,
            &[local.clone(), tailscale.clone(), tunnel],
            false,
        );
        assert_eq!(
            with_tunnel.primary_url.as_deref(),
            Some("https://demo.ngrok-free.app")
        );
        assert_eq!(with_tunnel.primary_label, "Tunnel (ngrok)");
        assert!(with_tunnel.has_multiple_urls);

        // Reversed priority order: Tailscale still wins.
        let all_urls = vec![
            local.clone(),
            bonjour.clone(),
            lan.clone(),
            tailscale.clone(),
        ];
        let model = server_footer_model(&running_pin, &all_urls, false);
        assert_eq!(
            model,
            ServerFooterModel {
                is_running: true,
                primary_url: Some("http://100.64.0.9:7420".to_string()),
                primary_label: "Tailscale".to_string(),
                primary_text: "http://100.64.0.9:7420".to_string(),
                badge_text: "PIN".to_string(),
                keep_awake_enabled: false,
                keep_awake_label: "Giữ thức: Tắt".to_string(),
                has_multiple_urls: true,
            }
        );

        // Without Tailscale: LAN wins over Bonjour and Local.
        let lan_model =
            server_footer_model(&running_pin, &[local.clone(), bonjour.clone(), lan], false);
        assert_eq!(
            lan_model.primary_url.as_deref(),
            Some("http://192.168.1.20:7420")
        );
        assert_eq!(lan_model.primary_label, "LAN");
        assert!(lan_model.has_multiple_urls);

        // Without Tailscale & LAN: Bonjour wins over Local.
        let bonjour_model = server_footer_model(&running_pin, &[local.clone(), bonjour], false);
        assert_eq!(
            bonjour_model.primary_url.as_deref(),
            Some("http://macbook.local:7420")
        );
        assert_eq!(bonjour_model.primary_label, "Bonjour");
        assert!(bonjour_model.has_multiple_urls);

        // Single Local endpoint -> has_multiple_urls is false.
        let single_local = server_footer_model(&running_pin, &[local], false);
        assert_eq!(
            single_local.primary_url.as_deref(),
            Some("http://localhost:7420")
        );
        assert_eq!(single_local.primary_label, "Local");
        assert!(!single_local.has_multiple_urls);

        // Empty access_urls -> falls back to status.local_url.
        let fallback = server_footer_model(&running_pin, &[], false);
        assert_eq!(
            fallback.primary_url.as_deref(),
            Some("http://localhost:7420")
        );
        assert_eq!(fallback.primary_label, "Local");
        assert_eq!(fallback.primary_text, "http://localhost:7420");
        assert!(!fallback.has_multiple_urls);
    }

    #[test]
    fn server_footer_model_formats_keep_awake_label_and_failed_state() {
        let running_open = ServerRuntimeStatus::Running {
            local_url: "http://127.0.0.1:8899".to_string(),
            bind_addr: "127.0.0.1:8899".to_string(),
            auth_enabled: false,
        };
        let awake_on = server_footer_model(&running_open, &[], true);
        assert!(awake_on.is_running);
        assert_eq!(awake_on.badge_text, "Mở");
        assert!(awake_on.keep_awake_enabled);
        assert_eq!(awake_on.keep_awake_label, "Giữ thức: Bật");

        let awake_off = server_footer_model(&running_open, &[], false);
        assert!(!awake_off.keep_awake_enabled);
        assert_eq!(awake_off.keep_awake_label, "Giữ thức: Tắt");

        let long_vn_error = "Không thể mở cổng 7420 vì địa chỉ đã được sử dụng\nbởi một tiến trình khác trên máy cục bộ";
        let urls = vec![
            AccessEndpoint {
                kind: AccessUrlKind::Tailscale,
                label: "Tailscale".to_string(),
                url: "http://100.64.0.9:7420".to_string(),
            },
            AccessEndpoint {
                kind: AccessUrlKind::Local,
                label: "Local".to_string(),
                url: "http://localhost:7420".to_string(),
            },
        ];
        let failed = server_footer_model(
            &ServerRuntimeStatus::Failed(long_vn_error.to_string()),
            &urls,
            true,
        );
        assert!(!failed.is_running);
        assert_eq!(failed.primary_url, None);
        assert_eq!(failed.primary_label, "");
        assert!(failed.primary_text.starts_with("Server tắt · "));
        assert!(failed.primary_text.ends_with('…'));
        assert!(!failed.primary_text.contains('\n'));
        assert_eq!(failed.badge_text, "Lỗi");
        assert!(failed.keep_awake_enabled);
        assert_eq!(failed.keep_awake_label, "Giữ thức: Bật");
        assert!(!failed.has_multiple_urls);

        let blank_failed = server_footer_model(
            &ServerRuntimeStatus::Failed("   \t\n ".to_string()),
            &[],
            false,
        );
        assert_eq!(blank_failed.primary_text, "Server tắt");
        assert_eq!(blank_failed.primary_url, None);
        assert_eq!(blank_failed.badge_text, "Lỗi");
        assert_eq!(blank_failed.keep_awake_label, "Giữ thức: Tắt");
    }

    #[test]
    fn auto_approve_label_helpers_format_all_scopes_and_inherited_badges() {
        use agent_desk_core::auto_approve::AutoApproveScope;

        assert_eq!(global_auto_approve_label(true), "Tự duyệt: Bật");
        assert_eq!(global_auto_approve_label(false), "Tự duyệt: Tắt");

        assert_eq!(
            project_auto_approve_label("agent-desk", true),
            "Tự duyệt agent-desk: Bật"
        );
        assert_eq!(
            project_auto_approve_label("agent-desk", false),
            "Tự duyệt agent-desk: Tắt"
        );
        assert_eq!(
            project_auto_approve_label("   ", true),
            "Tự duyệt dự án: Bật"
        );
        let long_vn = "Dự án rất dài tiếng Việt có dấu ă â đ ê ô ơ ư";
        let compact = project_auto_approve_label(long_vn, true);
        assert!(compact.starts_with("Tự duyệt "));
        assert!(compact.ends_with("…: Bật"));

        assert_eq!(
            session_auto_approve_badge(true, Some(AutoApproveScope::Session)),
            "Tự duyệt: Bật"
        );
        assert_eq!(
            session_auto_approve_badge(true, Some(AutoApproveScope::Global)),
            "Tự duyệt: Bật"
        );
        assert_eq!(
            session_auto_approve_badge(false, Some(AutoApproveScope::Global)),
            "Tự duyệt · Toàn cục"
        );
        assert_eq!(
            session_auto_approve_badge(false, Some(AutoApproveScope::Project)),
            "Tự duyệt · Dự án"
        );
        assert_eq!(session_auto_approve_badge(false, None), "Tự duyệt: Tắt");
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
        assert!(!should_refresh_diff_after_metadata_mutation(
            &ChatViewMode::Chat,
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
        assert_eq!(branch_preview_snippet(&empty_msg), "(tin nhắn trống)");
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
            "Nhánh từ Thiết kế giao diện (bước #4, 5 tin nhắn)"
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
            "Nhánh từ src-fallback (bước #-1, 2 tin nhắn)"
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
            "Nhánh từ Phiên gốc (bước #2, 2 tin nhắn)"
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
        assert_eq!(chat_rows.len(), 3);
        assert!(matches!(chat_rows.last(), Some(ChatRow::StreamingTurn)));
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
        assert_eq!(waiting_label, "Chờ subagent");
        assert_eq!(running_label, "Đang chạy");
        assert_ne!(waiting_color, running_color);
        assert_eq!(
            inbox_status_badge_meta(&SessionStatus::WaitingPermission, true).0,
            "Cần duyệt"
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
            Some(("Subagent: Kiểm thử, Đọc mã".to_string(), false))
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
            Some(("Subagent: Cấp quyền, Phân tích (+1)".to_string(), true))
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
            "Rảnh"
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
    fn spotlight_kind_badge_renders_workflow_badge_for_template_and_run() {
        use agent_desk_core::workflow::WorkflowRunStatus;

        assert_eq!(
            spotlight_kind_badge(&SpotlightItemKind::WorkflowTemplate {
                template_id: "wft-1".into(),
            }),
            ("Workflow", 0x0ea5e9)
        );
        assert_eq!(
            spotlight_kind_badge(&SpotlightItemKind::WorkflowRun {
                run_id: "wfr-1".into(),
                status: WorkflowRunStatus::Running,
                template_name: "Review".into(),
            }),
            ("Workflow", 0x0ea5e9)
        );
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
}
