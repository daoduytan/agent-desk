use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

use agent_desk_core::attachments::{
    ATTACHMENT_KIND_UPLOAD, MAX_IMAGE_ATTACHMENT_BYTES, MAX_PROMPT_ATTACHMENTS,
    save_uploaded_attachment,
};
use agent_desk_core::automation::MAX_AUTOMATION_FOLLOW_UP_STEPS;
use agent_desk_core::models::{
    AgentType, PromptAttachment, Session, SessionStatus, WorkspaceSnapshot,
};
use agent_desk_core::workflow::{
    CancelRunInput, CheckpointDecisionAction, CheckpointDecisionInput,
    MAX_FINISHED_WORKFLOW_RUNS_IN_STATE, ResumeRunAction, ResumeRunInput, StartRunInput,
    UpdateRunProjectInput, WorkflowEngine, WorkflowError, WorkflowRetrySessionMode, WorkflowRun,
    WorkflowRunStatus, WorkflowSessionMode, WorkflowStepKind, WorkflowStepSpec, WorkflowStepStatus,
    WorkflowTemplate,
};
use agent_desk_core::workspace_files::list_workspace_files;
use gpui::{
    AnyElement, Context, Div, ElementId, ExternalPaths, FontWeight, Image, ImageFormat,
    MouseButton, MouseDownEvent, ObjectFit, PathPromptOptions, Rgba, SharedString, Stateful,
    Window, div, img, prelude::*, px,
};

use crate::attachment_state::{
    AttachmentStateError, apply_at_mention_selection, extract_active_at_mention_query,
    format_attachment_size, is_base_query_char, is_valid_preceding_boundary,
    workspace_attachment_for_entry,
};
use crate::icons::{IconName, icon};
use crate::state::{
    ActiveModal, ChatViewMode, WorkspaceState, format_relative_time, normalize_project_key,
    project_name_from_path,
};
use crate::theme::{ThemeMode, ThemeTokens};
use crate::ui_kit;
use crate::view::{
    AgentDeskView, attachment_display_name, composer_workspace_path, empty_state_card,
    find_session_workspace_path, header_button, metadata_error_banner,
    normalize_project_path_for_compare, now_epoch_ms, rgb_alpha, truncate_chars,
};
use crate::workflow_state::{
    RunEditorSaveOp, WORKFLOW_TEMPLATE_VARIABLES, WorkflowAttachCombineMode, WorkflowAttachDraft,
    WorkflowRunFilter, WorkflowRunLauncherDraft, WorkflowRunLauncherMode,
    WorkflowRunStepsEditorDraft, WorkflowStepAttachmentMode, WorkflowStepDraft,
    WorkflowStepEditorTarget, WorkflowTab, WorkflowTemplateEditorDraft, WorkflowUiState,
    resolve_step_effective_workspace, run_editor_save_plan, step_card_preview_texts,
    step_display_title, workflow_run_status_label, workflow_session_mode_label,
    workflow_step_status_label,
};

/// Offline notice shown when the embedded local server / `WorkflowEngine` failed to start.
pub(crate) fn workflow_offline_banner_text() -> &'static str {
    "Máy chủ nội bộ chưa khởi động — Workflows tạm thời không khả dụng"
}

/// Synchronizes [`WorkflowUiState::offline_unavailable`] with embedded server availability.
pub(crate) fn apply_workflow_engine_availability(ui: &mut WorkflowUiState, has_engine: bool) {
    ui.set_offline_unavailable(!has_engine);
}

/// Formats a [`WorkflowError`] into a concise Vietnamese user-facing message.
pub(crate) fn format_workflow_error(err: &WorkflowError) -> String {
    match err.code() {
        Some("session_locked_by_workflow") => {
            "Workflow đang chạy bước trên phiên này — hãy Tạm dừng workflow trước khi gửi tin nhắn tay."
                .to_string()
        }
        Some("session_in_workflow") => {
            "Phiên đang gắn với workflow chưa kết thúc — hãy hoàn tất hoặc hủy workflow trước."
                .to_string()
        }
        Some("session_has_queue") => {
            "Phiên vẫn còn tin nhắn trong hàng chờ — hãy gửi hết hoặc xóa hàng chờ trước."
                .to_string()
        }
        Some("session_active") => {
            "Phiên đang chạy ở Antigravity IDE ngoài — vui lòng đợi hoàn tất trước khi gắn workflow."
                .to_string()
        }
        Some("workflow_template_not_found") => {
            "Không tìm thấy template workflow (có thể đã bị xóa).".to_string()
        }
        Some("workflow_run_not_found") => {
            "Không tìm thấy workflow run (có thể đã bị xóa).".to_string()
        }
        Some("invalid_transition") => {
            "Trạng thái workflow hiện tại không cho phép thực hiện thao tác này.".to_string()
        }
        Some("invalid_workspace") => "Thư mục dự án (workspace) không hợp lệ hoặc không tồn tại.".to_string(),
        Some("invalid_step") => format!("Cấu hình bước workflow không hợp lệ: {err}"),
        Some(_) => err.to_string(),
        None => match err {
            WorkflowError::RunnerUnavailable(msg) => format!("Workflow engine tạm thời chưa sẵn sàng: {msg}"),
            WorkflowError::Storage(core_err) => format!("Lỗi lưu trữ workflow: {core_err}"),
            _ => err.to_string(),
        },
    }
}

/// Selectable project / workspace entry for Workflow modals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkflowProjectOption {
    pub project_name: String,
    pub workspace_path: String,
}

/// Collects deduplicated, sorted project options from snapshot projects and sessions.
pub(crate) fn collect_workflow_project_options(
    snapshot: &WorkspaceSnapshot,
    synthetic_sessions: &HashMap<String, Session>,
) -> Vec<WorkflowProjectOption> {
    let mut by_norm_path: HashMap<String, WorkflowProjectOption> = HashMap::new();

    for proj in &snapshot.projects {
        let ws = proj.path.trim();
        let norm = normalize_project_path_for_compare(ws);
        if norm.is_empty() {
            continue;
        }
        let name = {
            let trimmed = proj.name.trim();
            if trimmed.is_empty() {
                project_name_from_path(ws)
            } else {
                trimmed.to_string()
            }
        };
        by_norm_path.entry(norm).or_insert(WorkflowProjectOption {
            project_name: name,
            workspace_path: ws.to_string(),
        });
    }

    for sess in snapshot.sessions.iter().chain(synthetic_sessions.values()) {
        let ws = sess.workspace_path.trim();
        let norm = normalize_project_path_for_compare(ws);
        if norm.is_empty() {
            continue;
        }
        let name = {
            let trimmed = sess.project_name.trim();
            if trimmed.is_empty() {
                project_name_from_path(ws)
            } else {
                trimmed.to_string()
            }
        };
        by_norm_path.entry(norm).or_insert(WorkflowProjectOption {
            project_name: name,
            workspace_path: ws.to_string(),
        });
    }

    let mut options: Vec<WorkflowProjectOption> = by_norm_path.into_values().collect();
    options.sort_by(|a, b| {
        a.project_name
            .to_lowercase()
            .cmp(&b.project_name.to_lowercase())
            .then_with(|| a.workspace_path.cmp(&b.workspace_path))
    });
    options
}

/// Selectable Antigravity session candidate for attaching a workflow run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkflowAttachSessionOption {
    pub id: String,
    pub title: String,
    pub project_name: String,
    pub workspace_path: String,
    pub status_hint: &'static str,
    pub disabled_reason: Option<&'static str>,
}

/// Collects Antigravity sessions eligible or listed for workflow attachment, prioritizing `workspace_filter`
/// and optionally excluding `exclude_session_id` (e.g. the currently selected session in Composer Attach).
pub(crate) fn collect_workflow_attachable_sessions(
    state: &WorkspaceState,
    workspace_filter: Option<&str>,
    exclude_session_id: Option<&str>,
) -> Vec<WorkflowAttachSessionOption> {
    let target_norm = workspace_filter
        .map(normalize_project_path_for_compare)
        .filter(|s| !s.is_empty());
    let excluded = exclude_session_id.map(str::trim).filter(|s| !s.is_empty());

    let mut items: Vec<(bool, i64, WorkflowAttachSessionOption)> = state
        .snapshot
        .sessions
        .iter()
        .chain(state.synthetic_sessions.values())
        .filter(|sess| excluded.is_none_or(|ex| sess.id.trim() != ex))
        .filter(|sess| sess.agent_type == AgentType::Antigravity && !sess.is_multi_agent)
        .filter(|sess| !sess.workspace_path.trim().is_empty())
        .map(|sess| {
            let title = if sess.title.trim().is_empty() {
                sess.id.clone()
            } else {
                sess.title.clone()
            };
            let in_wf = state.has_active_workflow_for_session(&sess.id);
            let has_queue = state
                .queued_prompts
                .get(&sess.id)
                .is_some_and(|q| !q.is_empty());
            let is_local = state.is_local_turn_active(&sess.id);
            let is_external = state.has_external_running_status(sess);

            let (status_hint, disabled_reason) = if in_wf {
                ("Đang trong workflow", Some("Đang gắn workflow khác"))
            } else if has_queue {
                ("Có hàng chờ", Some("Phiên đang có tin nhắn chờ"))
            } else if is_external {
                ("Đang chạy IDE ngoài", Some("Đang chạy ở IDE ngoài"))
            } else if is_local {
                ("Đang chạy (sẽ đợi xong)", None)
            } else {
                ("Sẵn sàng", None)
            };

            let ws_matches = target_norm.as_deref().is_some_and(|target| {
                normalize_project_path_for_compare(&sess.workspace_path) == target
            });

            (
                ws_matches,
                sess.updated_at_ms,
                WorkflowAttachSessionOption {
                    id: sess.id.clone(),
                    title,
                    project_name: sess.project_name.clone(),
                    workspace_path: sess.workspace_path.clone(),
                    status_hint,
                    disabled_reason,
                },
            )
        })
        .collect();

    items.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| {
                a.2.disabled_reason
                    .is_some()
                    .cmp(&b.2.disabled_reason.is_some())
            })
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.id.cmp(&b.2.id))
    });

    items.into_iter().map(|(_, _, opt)| opt).collect()
}

/// Returns the 24-bit RGB accent color for a [`WorkflowRunStatus`].
pub(crate) fn workflow_run_status_color(status: WorkflowRunStatus) -> u32 {
    match status {
        WorkflowRunStatus::Running => 0x22c55e,
        WorkflowRunStatus::WaitingCheckpoint => 0xf59e0b,
        WorkflowRunStatus::Paused => 0x06b6d4,
        WorkflowRunStatus::Completed => 0x10b981,
        WorkflowRunStatus::Failed => 0xef4444,
        WorkflowRunStatus::Cancelled => 0x71717a,
    }
}

/// Returns the 24-bit RGB accent color for a [`WorkflowStepStatus`].
pub(crate) fn workflow_step_status_color(status: WorkflowStepStatus) -> u32 {
    match status {
        WorkflowStepStatus::Pending => 0x71717a,
        WorkflowStepStatus::Running => 0x22c55e,
        WorkflowStepStatus::Waiting => 0xf59e0b,
        WorkflowStepStatus::Completed => 0x10b981,
        WorkflowStepStatus::Failed => 0xef4444,
        WorkflowStepStatus::Skipped => 0x64748b,
    }
}

#[derive(Clone, Copy)]
enum WorkflowTone {
    Neutral,
    Positive,
    Amber,
    Negative,
    Accent,
}

fn workflow_run_tone(status: WorkflowRunStatus) -> WorkflowTone {
    match status {
        WorkflowRunStatus::Running | WorkflowRunStatus::Completed => WorkflowTone::Positive,
        WorkflowRunStatus::WaitingCheckpoint | WorkflowRunStatus::Paused => WorkflowTone::Amber,
        WorkflowRunStatus::Failed => WorkflowTone::Negative,
        WorkflowRunStatus::Cancelled => WorkflowTone::Neutral,
    }
}

fn workflow_step_tone(status: WorkflowStepStatus) -> WorkflowTone {
    match status {
        WorkflowStepStatus::Running | WorkflowStepStatus::Completed => WorkflowTone::Positive,
        WorkflowStepStatus::Waiting => WorkflowTone::Amber,
        WorkflowStepStatus::Failed => WorkflowTone::Negative,
        WorkflowStepStatus::Pending | WorkflowStepStatus::Skipped => WorkflowTone::Neutral,
    }
}

fn wf_tone_colors(tone: WorkflowTone, p: &ThemeTokens) -> (Rgba, Rgba, Rgba) {
    match tone {
        WorkflowTone::Positive => (
            p.status_positive_surface,
            p.status_positive_border,
            p.status_positive_ink,
        ),
        WorkflowTone::Amber => (
            p.accent_amber_surface,
            p.accent_amber_border,
            p.accent_amber_ink,
        ),
        WorkflowTone::Negative => (
            p.status_negative_surface,
            p.status_negative_border,
            p.status_negative_ink,
        ),
        WorkflowTone::Accent => (
            Rgba {
                a: 0.14,
                ..p.accent_primary
            },
            Rgba {
                a: 0.40,
                ..p.accent_primary
            },
            p.accent_primary,
        ),
        WorkflowTone::Neutral => (p.bg_raised, p.border_strong, p.text_secondary),
    }
}

fn wf_status_pill(label: impl Into<SharedString>, tone: WorkflowTone, p: &ThemeTokens) -> Div {
    let (bg, border, ink) = wf_tone_colors(tone, p);
    div()
        .flex_shrink_0()
        .px(px(7.0))
        .py(px(1.5))
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .child(label.into())
}

fn wf_compact_pill(label: impl Into<SharedString>, tone: WorkflowTone, p: &ThemeTokens) -> Div {
    let (bg, border, ink) = wf_tone_colors(tone, p);
    div()
        .flex_shrink_0()
        .px(px(6.0))
        .py(px(1.0))
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .child(label.into())
}

/// Computes `(card_bg, accent_bar_color, hover_bg)` for a Column 2 workflow run row,
/// matching the session card visual language (`render_session_card_v2`).
fn wf_run_card_palette(
    status: WorkflowRunStatus,
    is_selected: bool,
    mode: ThemeMode,
    p: &ThemeTokens,
) -> (Rgba, Option<Rgba>, Rgba) {
    if is_selected {
        let accent = match status {
            WorkflowRunStatus::WaitingCheckpoint | WorkflowRunStatus::Paused => p.accent_amber_ink,
            WorkflowRunStatus::Failed => p.status_negative_ink,
            WorkflowRunStatus::Running => p.status_positive,
            _ => p.accent_primary,
        };
        let (bg, hover) = match status {
            WorkflowRunStatus::WaitingCheckpoint | WorkflowRunStatus::Paused => {
                (p.accent_amber_surface, p.accent_amber_hover)
            }
            WorkflowRunStatus::Failed => (p.status_negative_surface, p.status_negative_surface),
            _ => match mode {
                ThemeMode::Light => (p.bg_card, p.bg_card),
                ThemeMode::Dark => (p.bg_raised, p.bg_raised),
            },
        };
        return (bg, Some(accent), hover);
    }

    match status {
        WorkflowRunStatus::Running => (
            Rgba {
                a: 0.42,
                ..p.status_positive_surface
            },
            Some(p.status_positive),
            p.bg_session_hover,
        ),
        WorkflowRunStatus::WaitingCheckpoint | WorkflowRunStatus::Paused => (
            p.accent_amber_surface,
            Some(p.accent_amber_ink),
            p.accent_amber_hover,
        ),
        WorkflowRunStatus::Failed => (
            p.status_negative_surface,
            Some(p.status_negative),
            Rgba {
                a: 0.22,
                ..p.status_negative
            },
        ),
        WorkflowRunStatus::Completed | WorkflowRunStatus::Cancelled => (
            Rgba {
                a: 0.0,
                ..p.bg_card
            },
            None,
            p.bg_session_hover,
        ),
    }
}

fn wf_compact_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
    danger: bool,
    disabled: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let (bg, hover_bg, border, ink) = if primary {
        (
            p.btn_primary_bg,
            p.btn_primary_hover,
            p.btn_primary_bg,
            p.btn_primary_ink,
        )
    } else if danger {
        (
            p.status_negative_surface,
            p.status_negative_surface,
            p.status_negative_border,
            p.status_negative_ink,
        )
    } else {
        (p.bg_raised, p.bg_hover, p.border_strong, p.text_secondary)
    };
    div()
        .id(id)
        .flex_shrink_0()
        .px(px(9.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .when(!disabled, |el| {
            el.cursor_pointer().hover(move |s| s.bg(hover_bg))
        })
        .when(disabled, |el| el.opacity(0.45))
        .child(label.into())
}

/// Formats concise step progress text (`"Waiting for current turn"`, `"Step X/Y"`, or `"Completed X/Y"`).
pub(crate) fn workflow_run_step_progress_label(run: &WorkflowRun) -> String {
    let total = run.steps.len();
    if run.waiting_current_turn {
        return format!("Waiting for current turn ({total} steps)");
    }
    if total == 0 {
        return "0 steps".to_string();
    }
    if run.status == WorkflowRunStatus::Completed {
        return format!("Completed {total}/{total}");
    }
    let idx = usize::try_from(run.current_step_index)
        .unwrap_or(0)
        .saturating_add(1)
        .min(total);
    format!("Step {idx}/{total}")
}

/// Returns a concise English status label for the inline Chat workflow strip.
pub(crate) fn workflow_strip_status_label(status: WorkflowRunStatus) -> &'static str {
    match status {
        WorkflowRunStatus::Running => "Running",
        WorkflowRunStatus::WaitingCheckpoint => "Waiting Approval",
        WorkflowRunStatus::Paused => "Paused",
        WorkflowRunStatus::Completed => "Completed",
        WorkflowRunStatus::Failed => "Failed",
        WorkflowRunStatus::Cancelled => "Cancelled",
    }
}

/// Formats a workflow step display title in English (`"Step N: <title>"`) for checkpoint UI.
pub(crate) fn workflow_checkpoint_step_title(spec: &WorkflowStepSpec, index: usize) -> String {
    let step_num = index.saturating_add(1);
    let raw_title = spec.title.trim();
    let base = if !raw_title.is_empty() {
        raw_title.to_string()
    } else {
        match spec.kind {
            WorkflowStepKind::Checkpoint => "Checkpoint".to_string(),
            WorkflowStepKind::UpdateTaskStatus => "Update Task".to_string(),
            WorkflowStepKind::EvaluateResult => "Evaluate Result".to_string(),
            WorkflowStepKind::RunScript => "Run Script".to_string(),
            WorkflowStepKind::AgentPrompt => {
                match spec.session_mode.unwrap_or(WorkflowSessionMode::Continue) {
                    WorkflowSessionMode::Continue => "Continue Session".to_string(),
                    WorkflowSessionMode::New => "New Session".to_string(),
                    WorkflowSessionMode::NewSub => "Subagent Session".to_string(),
                    WorkflowSessionMode::Existing => "Existing Session".to_string(),
                }
            }
        }
    };
    format!("Step {step_num}: {base}")
}

/// Builds a stable toggle key for `expanded_rendered_steps` / `expanded_output_steps`.
pub(crate) fn workflow_step_toggle_key(run_id: &str, step_id: &str, step_index: usize) -> String {
    let clean_step = step_id.trim();
    if clean_step.is_empty() {
        format!("{run_id}:idx-{step_index}")
    } else {
        format!("{run_id}:{clean_step}")
    }
}

/// Resolves the selected retry target index when `selected` is valid, otherwise falls back to
/// the most recent earlier `agent_prompt` step.
pub(crate) fn effective_checkpoint_retry_target(
    selected: Option<usize>,
    targets: &[(usize, String)],
) -> Option<usize> {
    selected
        .filter(|idx| targets.iter().any(|(candidate, _)| candidate == idx))
        .or_else(|| targets.last().map(|(idx, _)| *idx))
}

/// Returns `true` when Desktop must retain a queued prompt instead of dispatching it to ACP.
pub(crate) fn should_retain_queued_prompt_on_workflow_guard(
    state_has_active_workflow: bool,
    engine_has_active_run: Option<bool>,
) -> bool {
    state_has_active_workflow || engine_has_active_run == Some(true)
}

/// Returns the conflict code blocking session deletion / project move, prioritizing `"session_in_workflow"`.
pub(crate) fn session_mutation_workflow_error_code(
    state_has_workflow: bool,
    engine_has_workflow: Option<bool>,
    other_active: bool,
) -> Option<&'static str> {
    if state_has_workflow || engine_has_workflow == Some(true) {
        Some("session_in_workflow")
    } else if other_active {
        Some("session_active")
    } else {
        None
    }
}

/// Returns `true` when `err` represents stale workflow state (`InvalidTransition` or `Conflict`)
/// that should trigger a background workflow refresh.
pub(crate) fn should_refresh_workflows_on_error(err: &WorkflowError) -> bool {
    matches!(
        err,
        WorkflowError::InvalidTransition { .. } | WorkflowError::Conflict { .. }
    )
}

/// Outcome of reconciling a background reload's workflow snapshot against `workflow_refresh_generation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackgroundWorkflowReloadResolution {
    ApplyResult,
    RefetchFromEngine,
    MarkOffline,
}

/// Decides how `finish_background_reload` reconciles `workflows_result` against the current
/// `workflow_refresh_generation` so older reloads cannot clobber newer workflow mutations.
pub(crate) fn resolve_background_workflow_reload(
    has_workflows_result: bool,
    expected_generation: u64,
    current_generation: u64,
) -> BackgroundWorkflowReloadResolution {
    if !has_workflows_result {
        BackgroundWorkflowReloadResolution::MarkOffline
    } else if should_apply_workflow_refresh(expected_generation, current_generation) {
        BackgroundWorkflowReloadResolution::ApplyResult
    } else {
        BackgroundWorkflowReloadResolution::RefetchFromEngine
    }
}

/// Returns `true` when an async workflow refresh response matches the latest expected generation.
pub(crate) fn should_apply_workflow_refresh(
    expected_generation: u64,
    current_generation: u64,
) -> bool {
    expected_generation == current_generation
}

/// Returns `state.workflows.action_error` for Chat view status banners when viewing `Chat` or `Diff`
/// without an active modal.
pub(crate) fn workflow_action_error_for_status_banner<'a>(
    chat_view_mode: &ChatViewMode,
    active_modal: &ActiveModal,
    action_error: Option<&'a str>,
) -> Option<&'a str> {
    (matches!(chat_view_mode, ChatViewMode::Chat | ChatViewMode::Diff)
        && *active_modal == ActiveModal::None)
        .then_some(action_error)
        .flatten()
}

/// Returns `true` when submitting a workflow modal may safely close the currently open modal.
pub(crate) fn should_close_workflow_modal_on_submit(
    active_modal: &ActiveModal,
    is_template_editor: bool,
) -> bool {
    if is_template_editor {
        matches!(active_modal, ActiveModal::WorkflowTemplateEditor { .. })
    } else {
        matches!(active_modal, ActiveModal::WorkflowRunLauncher { .. })
    }
}

/// Visible resume/retry/skip controls for a `Paused` or `Failed` workflow run detail header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkflowRunDetailActions {
    pub can_direct_resume: bool,
    pub can_retry_modes: bool,
    pub can_skip: bool,
}

impl WorkflowRunDetailActions {
    /// Computes which resume/retry/skip actions are valid without duplicating `Reuse` retry and
    /// generic resume on `Paused + Pending` agent prompt steps.
    pub(crate) fn for_run(run: &WorkflowRun) -> Option<Self> {
        if !matches!(
            run.status,
            WorkflowRunStatus::Paused | WorkflowRunStatus::Failed
        ) {
            return None;
        }
        let current_step = usize::try_from(run.current_step_index)
            .ok()
            .and_then(|idx| run.steps.get(idx));
        let can_retry_modes = !run.waiting_current_turn
            && run.waiting_target_session_id.trim().is_empty()
            && current_step.is_some_and(|st| {
                st.spec.kind == WorkflowStepKind::AgentPrompt
                    && matches!(
                        st.status,
                        WorkflowStepStatus::Failed | WorkflowStepStatus::Pending
                    )
            });
        let can_direct_resume = !can_retry_modes
            && (run.waiting_current_turn
                || !run.waiting_target_session_id.trim().is_empty()
                || current_step.is_none_or(|st| {
                    matches!(
                        st.status,
                        WorkflowStepStatus::Running
                            | WorkflowStepStatus::Pending
                            | WorkflowStepStatus::Waiting
                            | WorkflowStepStatus::Completed
                            | WorkflowStepStatus::Skipped
                    )
                }));
        let can_skip = !run.waiting_current_turn
            && (!run.waiting_target_session_id.trim().is_empty()
                || current_step.is_some_and(|st| {
                    matches!(
                        st.status,
                        WorkflowStepStatus::Failed | WorkflowStepStatus::Pending
                    )
                }));
        Some(Self {
            can_direct_resume,
            can_retry_modes,
            can_skip,
        })
    }
}

const TEMPLATE_ALLOWED_SESSION_MODES: [WorkflowSessionMode; 3] = [
    WorkflowSessionMode::Continue,
    WorkflowSessionMode::New,
    WorkflowSessionMode::NewSub,
];

const ATTACH_ALLOWED_SESSION_MODES: [WorkflowSessionMode; 4] = [
    WorkflowSessionMode::Continue,
    WorkflowSessionMode::New,
    WorkflowSessionMode::NewSub,
    WorkflowSessionMode::Existing,
];

/// Returns the allowed session modes for a step editor (`Existing` is hidden in Template editor).
pub(crate) fn allowed_session_modes_for_step_editor(
    target: WorkflowStepEditorTarget,
) -> &'static [WorkflowSessionMode] {
    match target {
        WorkflowStepEditorTarget::Template | WorkflowStepEditorTarget::CustomRun => {
            &TEMPLATE_ALLOWED_SESSION_MODES
        }
        WorkflowStepEditorTarget::Attach
        | WorkflowStepEditorTarget::RunEditor
        | WorkflowStepEditorTarget::AutomationFollowUp => &ATTACH_ALLOWED_SESSION_MODES,
    }
}

/// Returns the active session ID to exclude from Composer Attach handoff/existing targets when
/// not drafting a new session.
pub(crate) fn composer_attach_exclude_session_id(state: &WorkspaceState) -> Option<&str> {
    if state.new_session_draft.is_none() {
        state.selected_session_id.as_deref()
    } else {
        None
    }
}

/// Clears any Composer attach draft/popover when the active non-draft session gains an active
/// workflow, returning `(cleared_attach_or_popover, should_close_attach_modal)`.
pub(crate) fn reconcile_composer_attach_on_workflow_refresh(
    state: &mut WorkspaceState,
) -> (bool, bool) {
    let has_active_wf = state.new_session_draft.is_none()
        && state
            .selected_session_id
            .as_deref()
            .is_some_and(|sid| state.has_active_workflow_for_session(sid));
    if !has_active_wf {
        return (false, false);
    }
    let had_attach_or_popover =
        state.workflows.attach.is_some() || state.workflows.attach_popover_open;
    let should_close_attach_modal = matches!(state.active_modal, ActiveModal::WorkflowAttachEditor);
    state.workflows.set_attach(None);
    state.workflows.attach_popover_open = false;
    (had_attach_or_popover, should_close_attach_modal)
}

/// Returns `true` when the Composer `+ Chain steps` trigger must be disabled.
pub(crate) fn is_workflow_attach_disabled(state: &WorkspaceState) -> bool {
    if !state.composer_eligibility().is_editable() || state.workflows.offline_unavailable {
        return true;
    }
    if state.new_session_draft.is_none() {
        if state.active_composer_agent_type() != AgentType::Antigravity {
            return true;
        }
        if state
            .active_session()
            .is_some_and(|sess| sess.is_multi_agent)
        {
            return true;
        }
        return state
            .selected_session_id
            .as_deref()
            .is_some_and(|sid| state.has_active_workflow_for_session(sid));
    }
    false
}

/// Returns the workspace path used to prioritize attachable/target sessions in Composer attach UI.
pub(crate) fn active_attach_workspace_filter(state: &WorkspaceState) -> Option<&str> {
    if let Some(draft) = state.new_session_draft.as_ref() {
        let ws = draft.workspace_path.trim();
        (!ws.is_empty()).then_some(ws)
    } else {
        state
            .active_session()
            .map(|sess| sess.workspace_path.trim())
            .filter(|ws| !ws.is_empty())
    }
}

/// Returns `(project_name, workspace_path)` for scoping saved workflow templates to the active
/// composer target (existing session or new-session draft), matching Go `WorkflowAttachControl`.
pub(crate) fn active_attach_project_context(
    state: &WorkspaceState,
) -> (Option<&str>, Option<&str>) {
    if let Some(draft) = state.new_session_draft.as_ref() {
        let proj = draft.project_name.trim();
        let ws = draft.workspace_path.trim();
        (
            (!proj.is_empty()).then_some(proj),
            (!ws.is_empty()).then_some(ws),
        )
    } else if let Some(sess) = state.active_session() {
        let proj = sess.project_name.trim();
        let ws = sess.workspace_path.trim();
        (
            (!proj.is_empty()).then_some(proj),
            (!ws.is_empty()).then_some(ws),
        )
    } else {
        (state.selected_project.as_deref(), None)
    }
}

/// Returns `true` when the active session is currently busy (`Running` or `WaitingPermission`),
/// used to label quick-attach execution `"Queue now"` instead of `"Run now"` like Go.
pub(crate) fn is_active_session_busy_for_workflow(state: &WorkspaceState) -> bool {
    if state.new_session_draft.is_some() {
        return false;
    }
    state.active_session().is_some_and(|sess| {
        matches!(
            sess.status,
            SessionStatus::Running | SessionStatus::WaitingPermission
        )
    })
}

pub(crate) fn workflow_badge(
    label: impl Into<SharedString>,
    color_rgb: u32,
    p: &'static crate::theme::ThemeTokens,
) -> Div {
    let ink = crate::theme::status_ink_for_hex(color_rgb, p);
    div()
        .flex_shrink_0()
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(999.0))
        .border_1()
        .border_color(gpui::Rgba { a: 0.38, ..ink })
        .bg(gpui::Rgba { a: 0.14, ..ink })
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .child(label.into())
}

pub(crate) fn workflow_action_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    bg_hex: u32,
    hover_hex: u32,
    text_hex: u32,
    disabled: bool,
    p: &'static crate::theme::ThemeTokens,
) -> Stateful<Div> {
    let mut btn = div()
        .id(id)
        .flex_shrink_0()
        .px(px(9.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .text_xs()
        .font_weight(FontWeight::MEDIUM);
    if disabled {
        btn = btn
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .text_color(p.text_muted);
    } else {
        let is_primary = matches!(bg_hex, 0x2563eb | 0x1d4ed8);
        let is_danger = matches!(bg_hex, 0xdc2626 | 0xb91c1c | 0x7f1d1d | 0x991b1b);
        let is_amber = matches!(bg_hex, 0xd97706 | 0xb45309 | 0x78350f);
        let is_green = matches!(bg_hex, 0x16a34a | 0x15803d | 0x14532d);
        let (bg, hover, fg, border) = if is_primary {
            (
                p.btn_primary_bg,
                p.btn_primary_hover,
                p.btn_primary_ink,
                p.btn_primary_bg,
            )
        } else if is_danger {
            (
                p.status_negative_surface,
                gpui::Rgba {
                    a: 0.28,
                    ..p.status_negative
                },
                p.status_negative_ink,
                p.status_negative_border,
            )
        } else if is_amber {
            (
                p.accent_amber_surface,
                p.accent_amber_hover,
                p.accent_amber_ink,
                p.accent_amber_border,
            )
        } else if is_green {
            (
                p.status_positive_surface,
                p.status_positive_hover,
                p.status_positive_ink,
                p.status_positive_border,
            )
        } else {
            let _ = (hover_hex, text_hex);
            (p.bg_raised, p.bg_hover, p.text_secondary, p.border_hairline)
        };
        btn = btn
            .border_1()
            .border_color(border)
            .bg(bg)
            .hover(move |style| style.bg(hover))
            .cursor_pointer()
            .text_color(fg);
    }
    btn.child(label.into())
}

fn execute_workflow_action_blocking<F>(
    engine: &WorkflowEngine,
    now_ms: i64,
    action: F,
) -> Result<(Vec<WorkflowTemplate>, Vec<WorkflowRun>), WorkflowError>
where
    F: FnOnce(&WorkflowEngine, i64) -> Result<(), WorkflowError>,
{
    action(engine, now_ms)?;
    let templates = engine.list_templates()?;
    let runs = engine.list_runs_for_state(MAX_FINISHED_WORKFLOW_RUNS_IN_STATE)?;
    Ok((templates, runs))
}

/// Starts a workflow run on `engine` and reloads the updated template and run lists.
pub(crate) fn execute_start_run_blocking(
    engine: &WorkflowEngine,
    input: StartRunInput,
    now_ms: i64,
) -> Result<(String, Vec<WorkflowTemplate>, Vec<WorkflowRun>), WorkflowError> {
    let started = engine.start_run(input, now_ms)?;
    let templates = engine.list_templates()?;
    let runs = engine.list_runs_for_state(MAX_FINISHED_WORKFLOW_RUNS_IN_STATE)?;
    Ok((started.id, templates, runs))
}

/// Outcome of executing [`run_editor_save_plan`] against [`WorkflowEngine`].
#[derive(Debug)]
pub(crate) enum RunEditorSaveOutcome {
    Saved {
        run_id: String,
        templates: Vec<WorkflowTemplate>,
        runs: Vec<WorkflowRun>,
    },
    StepsFailed {
        error: WorkflowError,
    },
    ProjectFailedAfterStepsSaved {
        error: WorkflowError,
        saved_run: Option<Box<WorkflowRun>>,
        templates: Option<Vec<WorkflowTemplate>>,
        runs: Option<Vec<WorkflowRun>>,
    },
}

/// Executes `save_plan` sequentially on `engine` (`Steps` before `Project`), aborting immediately if
/// `update_run_steps` fails and preserving saved run/list state if `update_run_project` fails.
pub(crate) fn execute_run_editor_save_blocking(
    engine: &WorkflowEngine,
    run_id: &str,
    steps: Vec<WorkflowStepSpec>,
    save_plan: &[RunEditorSaveOp],
    project_input: Option<UpdateRunProjectInput>,
    now_ms: i64,
) -> RunEditorSaveOutcome {
    let mut saved_run: Option<WorkflowRun> = None;
    let mut steps_saved = false;

    for op in save_plan {
        match op {
            RunEditorSaveOp::Steps => {
                match engine.update_run_steps(run_id, steps.clone(), now_ms) {
                    Ok(updated) => {
                        saved_run = Some(updated);
                        steps_saved = true;
                    }
                    Err(err) => return RunEditorSaveOutcome::StepsFailed { error: err },
                }
            }
            RunEditorSaveOp::Project => {
                let Some(input) = project_input.clone() else {
                    continue;
                };
                if let Err(err) = engine.update_run_project(run_id, input, now_ms) {
                    if steps_saved {
                        let templates = engine.list_templates().ok();
                        let runs = engine
                            .list_runs_for_state(MAX_FINISHED_WORKFLOW_RUNS_IN_STATE)
                            .ok();
                        return RunEditorSaveOutcome::ProjectFailedAfterStepsSaved {
                            error: err,
                            saved_run: saved_run.map(Box::new),
                            templates,
                            runs,
                        };
                    }
                    return RunEditorSaveOutcome::StepsFailed { error: err };
                }
            }
        }
    }

    match (
        engine.list_templates(),
        engine.list_runs_for_state(MAX_FINISHED_WORKFLOW_RUNS_IN_STATE),
    ) {
        (Ok(templates), Ok(runs)) => RunEditorSaveOutcome::Saved {
            run_id: run_id.to_string(),
            templates,
            runs,
        },
        (Err(err), _) | (_, Err(err)) => {
            if steps_saved {
                RunEditorSaveOutcome::ProjectFailedAfterStepsSaved {
                    error: err,
                    saved_run: saved_run.map(Box::new),
                    templates: None,
                    runs: None,
                }
            } else {
                RunEditorSaveOutcome::StepsFailed { error: err }
            }
        }
    }
}

/// Payload source for a workflow step-editor upload (picked file vs pasted
/// clipboard image bytes).
enum WfStepUploadSource {
    File(PathBuf),
    Bytes(Vec<u8>),
}

impl AgentDeskView {
    /// Replaces cached templates and runs while reconciling any open `run_editor` step inputs.
    pub(crate) fn apply_replaced_workflows(
        &mut self,
        templates: Vec<WorkflowTemplate>,
        runs: Vec<WorkflowRun>,
        cx: &mut Context<Self>,
    ) {
        let prev_run_editor_step = self.state.workflows.run_editor.as_ref().map(|ed| {
            (
                ed.run_id.clone(),
                ed.active_step_index,
                ed.steps.get(ed.active_step_index).cloned(),
            )
        });
        self.state.replace_workflows(templates, runs);
        if let Some((prev_run_id, prev_idx, prev_step)) = prev_run_editor_step {
            if self.state.workflows.run_editor.is_none() {
                self.wf_run_editor_workspace_input
                    .update(cx, |input, cx| input.restore_text(String::new(), cx));
                if self.state.active_modal == ActiveModal::None {
                    self.wf_step_title_input
                        .update(cx, |input, cx| input.restore_text(String::new(), cx));
                    self.wf_step_prompt_input
                        .update(cx, |input, cx| input.restore_text(String::new(), cx));
                }
            } else if let Some(ed) = self.state.workflows.run_editor.as_ref()
                && self.active_step_editor_target() == Some(WorkflowStepEditorTarget::RunEditor)
            {
                let curr_step = ed.steps.get(ed.active_step_index);
                if ed.run_id != prev_run_id
                    || ed.active_step_index != prev_idx
                    || curr_step != prev_step.as_ref()
                {
                    self.sync_workflow_step_inputs_to_active_step(cx);
                }
            }
        }
        let (had_attach_or_popover, should_close_attach_modal) =
            reconcile_composer_attach_on_workflow_refresh(&mut self.state);
        if should_close_attach_modal {
            self.close_active_modal_without_focus(cx);
        } else if had_attach_or_popover {
            self.sync_composer_state(cx);
        }
    }

    /// Refreshes workflow templates and runs from the shared [`WorkflowEngine`] on the background executor.
    pub(crate) fn refresh_workflows_from_engine(&mut self, cx: &mut Context<Self>) {
        self.workflow_refresh_generation = self.workflow_refresh_generation.saturating_add(1);
        let generation = self.workflow_refresh_generation;

        let Some(engine) = self.server_handle.as_ref().map(|h| h.workflow_engine()) else {
            apply_workflow_engine_availability(&mut self.state.workflows, false);
            cx.notify();
            return;
        };

        apply_workflow_engine_availability(&mut self.state.workflows, true);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let templates = engine.list_templates()?;
                    let runs = engine.list_runs_for_state(MAX_FINISHED_WORKFLOW_RUNS_IN_STATE)?;
                    Ok::<_, WorkflowError>((templates, runs))
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if !should_apply_workflow_refresh(generation, view.workflow_refresh_generation) {
                    return;
                }
                match result {
                    Ok((templates, runs)) => {
                        view.apply_replaced_workflows(templates, runs, cx);
                        view.sync_workflow_checkpoint_note_input(cx);
                        view.sync_composer_state(cx);
                    }
                    Err(err) => {
                        view.state.workflows.action_error = Some(format_workflow_error(&err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_open_workflows(
        &mut self,
        tab: WorkflowTab,
        run_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.open_workflows(tab, run_id);
        self.sync_workflow_checkpoint_note_input(cx);
        self.sync_composer_state(cx);
        self.handle_voice_target_changed(cx);
        self.refresh_workflows_from_engine(cx);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn handle_open_workflow_session(
        &mut self,
        session_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sid = session_id.trim().to_string();
        if sid.is_empty() {
            return;
        }
        self.update_selection_and_notify(cx, move |state| {
            state.select_session_from_spotlight(&sid);
        });
        if self.state.composer_eligibility().is_editable() {
            let focus = self.composer.read(cx).focus_handle().clone();
            window.focus(&focus);
        } else {
            window.focus(&self.focus_handle);
        }
    }

    pub(crate) fn sync_workflow_checkpoint_note_input(&mut self, cx: &mut Context<Self>) {
        let active_cp_run = match self.state.chat_view_mode {
            ChatViewMode::Workflows => self
                .state
                .workflows
                .selected_run()
                .filter(|run| run.status == WorkflowRunStatus::WaitingCheckpoint),
            ChatViewMode::Chat if self.state.new_session_draft.is_none() => self
                .state
                .selected_session_id
                .as_deref()
                .and_then(|sid| self.state.active_workflow_for_session(sid))
                .filter(|run| run.status == WorkflowRunStatus::WaitingCheckpoint),
            _ => None,
        };
        let next_key = active_cp_run.map(|run| (run.id.clone(), run.current_step_index));
        if self.synced_wf_checkpoint_key != next_key {
            self.synced_wf_checkpoint_key = next_key;
            self.wf_checkpoint_note_input.update(cx, |input, cx| {
                input.restore_text(String::new(), cx);
            });
            self.state.workflows.checkpoint_retry_target_index = None;
        }
    }

    pub(crate) fn clear_workflow_modal_inputs(&mut self, cx: &mut Context<Self>) {
        self.state.workflows.template_editor.error = None;
        self.state.workflows.run_launcher.error = None;
        for input in [
            &self.wf_tpl_name_input,
            &self.wf_tpl_desc_input,
            &self.wf_run_name_input,
            &self.wf_run_session_title_input,
            &self.wf_run_input_title_input,
            &self.wf_run_input_desc_input,
            &self.wf_step_title_input,
            &self.wf_step_prompt_input,
            &self.wf_run_editor_workspace_input,
        ] {
            input.update(cx, |view, cx| view.restore_text(String::new(), cx));
        }
    }

    fn sync_workflow_template_inputs_from_draft(&mut self, cx: &mut Context<Self>) {
        let name = self.state.workflows.template_editor.name.clone();
        let desc = self.state.workflows.template_editor.description.clone();
        self.wf_tpl_name_input
            .update(cx, |input, cx| input.restore_text(name, cx));
        self.wf_tpl_desc_input
            .update(cx, |input, cx| input.restore_text(desc, cx));
    }

    fn sync_workflow_run_inputs_from_draft(&mut self, cx: &mut Context<Self>) {
        let draft = &self.state.workflows.run_launcher;
        let name = draft.name.clone();
        let session_title = draft.session_title.clone();
        let input_title = draft.input_title.clone();
        let input_desc = draft.input_description.clone();
        self.wf_run_name_input
            .update(cx, |input, cx| input.restore_text(name, cx));
        self.wf_run_session_title_input
            .update(cx, |input, cx| input.restore_text(session_title, cx));
        self.wf_run_input_title_input
            .update(cx, |input, cx| input.restore_text(input_title, cx));
        self.wf_run_input_desc_input
            .update(cx, |input, cx| input.restore_text(input_desc, cx));
    }

    pub(crate) fn active_step_editor_target(&self) -> Option<WorkflowStepEditorTarget> {
        match &self.state.active_modal {
            ActiveModal::WorkflowTemplateEditor { .. } => Some(WorkflowStepEditorTarget::Template),
            ActiveModal::WorkflowRunLauncher { .. }
                if self.state.workflows.run_launcher.mode == WorkflowRunLauncherMode::Custom =>
            {
                Some(WorkflowStepEditorTarget::CustomRun)
            }
            ActiveModal::WorkflowAttachEditor => Some(WorkflowStepEditorTarget::Attach),
            ActiveModal::AutomationJobEditor if self.state.automations.editor.is_some() => {
                Some(WorkflowStepEditorTarget::AutomationFollowUp)
            }
            ActiveModal::None
                if self.state.chat_view_mode == ChatViewMode::Workflows
                    && self.state.workflows.tab == WorkflowTab::Runs
                    && self.state.workflows.run_editor.as_ref().is_some_and(|ed| {
                        self.state.workflows.selected_run_id.as_deref() == Some(ed.run_id.as_str())
                    }) =>
            {
                Some(WorkflowStepEditorTarget::RunEditor)
            }
            _ => None,
        }
    }

    fn resolve_project_name_for_workspace(&self, workspace_path: &str) -> String {
        let norm = normalize_project_path_for_compare(workspace_path);
        if norm.is_empty() {
            return String::new();
        }
        collect_workflow_project_options(&self.state.snapshot, &self.state.synthetic_sessions)
            .into_iter()
            .find(|opt| normalize_project_path_for_compare(&opt.workspace_path) == norm)
            .map(|opt| opt.project_name)
            .unwrap_or_default()
    }

    pub(crate) fn sync_workflow_step_inputs_to_active_step(&mut self, cx: &mut Context<Self>) {
        // Step switches restore prompt text — any open `@` mention popup is
        // stale and must be dismissed (spec §4.2.3).
        self.dismiss_wf_step_mention_popup(cx);
        let Some(target) = self.active_step_editor_target() else {
            return;
        };
        let (title, prompt, is_agent) = match target {
            WorkflowStepEditorTarget::Template => {
                let d = &self.state.workflows.template_editor;
                let step = d.steps.get(d.active_step_index);
                (
                    step.map(|s| s.title.clone()).unwrap_or_default(),
                    step.map(|s| s.prompt.clone()).unwrap_or_default(),
                    step.is_some_and(|s| s.kind == WorkflowStepKind::AgentPrompt),
                )
            }
            WorkflowStepEditorTarget::CustomRun => {
                let d = &self.state.workflows.run_launcher;
                let step = d.custom_steps.get(d.active_custom_step_index);
                (
                    step.map(|s| s.title.clone()).unwrap_or_default(),
                    step.map(|s| s.prompt.clone()).unwrap_or_default(),
                    step.is_some_and(|s| s.kind == WorkflowStepKind::AgentPrompt),
                )
            }
            WorkflowStepEditorTarget::Attach => {
                let step = self
                    .state
                    .workflows
                    .attach
                    .as_ref()
                    .and_then(|d| d.steps.get(d.active_step_index));
                (
                    step.map(|s| s.title.clone()).unwrap_or_default(),
                    step.map(|s| s.prompt.clone()).unwrap_or_default(),
                    step.is_some_and(|s| s.kind == WorkflowStepKind::AgentPrompt),
                )
            }
            WorkflowStepEditorTarget::RunEditor => {
                let step = self
                    .state
                    .workflows
                    .run_editor
                    .as_ref()
                    .and_then(|d| d.steps.get(d.active_step_index));
                (
                    step.map(|s| s.title.clone()).unwrap_or_default(),
                    step.map(|s| s.prompt.clone()).unwrap_or_default(),
                    step.is_some_and(|s| s.kind == WorkflowStepKind::AgentPrompt),
                )
            }
            WorkflowStepEditorTarget::AutomationFollowUp => {
                let step = self
                    .state
                    .automations
                    .editor
                    .as_ref()
                    .and_then(|d| d.follow_up_steps.get(d.active_follow_up_step_index));
                (
                    step.map(|s| s.title.clone()).unwrap_or_default(),
                    step.map(|s| s.prompt.clone()).unwrap_or_default(),
                    step.is_some_and(|s| s.kind == WorkflowStepKind::AgentPrompt),
                )
            }
        };

        if self.wf_step_title_input.read(cx).content() != title {
            self.wf_step_title_input
                .update(cx, |input, cx| input.restore_text(title, cx));
        }
        if is_agent && self.wf_step_prompt_input.read(cx).content() != prompt {
            self.wf_step_prompt_input
                .update(cx, |input, cx| input.restore_text(prompt, cx));
        } else if !is_agent && !self.wf_step_prompt_input.read(cx).content().is_empty() {
            self.wf_step_prompt_input
                .update(cx, |input, cx| input.restore_text(String::new(), cx));
        }
    }

    pub(crate) fn flush_workflow_modal_inputs_to_draft(&mut self, cx: &Context<Self>) {
        match &self.state.active_modal {
            ActiveModal::WorkflowTemplateEditor { .. } => {
                let name = self.wf_tpl_name_input.read(cx).content().to_string();
                let desc = self.wf_tpl_desc_input.read(cx).content().to_string();
                let step_title = self.wf_step_title_input.read(cx).content().to_string();
                let step_prompt = self.wf_step_prompt_input.read(cx).content().to_string();

                let draft = &mut self.state.workflows.template_editor;
                draft.name = name;
                draft.description = desc;
                if let Some(step) = draft.steps.get_mut(draft.active_step_index) {
                    step.title = step_title;
                    if step.kind == WorkflowStepKind::AgentPrompt {
                        step.prompt = step_prompt;
                    }
                }
            }
            ActiveModal::WorkflowRunLauncher { .. } => {
                let run_name = self.wf_run_name_input.read(cx).content().to_string();
                let session_title = self
                    .wf_run_session_title_input
                    .read(cx)
                    .content()
                    .to_string();
                let input_title = self.wf_run_input_title_input.read(cx).content().to_string();
                let input_desc = self.wf_run_input_desc_input.read(cx).content().to_string();
                let step_title = self.wf_step_title_input.read(cx).content().to_string();
                let step_prompt = self.wf_step_prompt_input.read(cx).content().to_string();

                let draft = &mut self.state.workflows.run_launcher;
                draft.name = run_name;
                draft.session_title = session_title;
                draft.input_title = input_title;
                draft.input_description = input_desc;
                if draft.mode == WorkflowRunLauncherMode::Custom
                    && let Some(step) = draft.custom_steps.get_mut(draft.active_custom_step_index)
                {
                    step.title = step_title;
                    if step.kind == WorkflowStepKind::AgentPrompt {
                        step.prompt = step_prompt;
                    }
                }
            }
            ActiveModal::WorkflowAttachEditor => {
                let step_title = self.wf_step_title_input.read(cx).content().to_string();
                let step_prompt = self.wf_step_prompt_input.read(cx).content().to_string();
                if let Some(draft) = &mut self.state.workflows.attach
                    && let Some(step) = draft.steps.get_mut(draft.active_step_index)
                {
                    step.title = step_title;
                    if step.kind == WorkflowStepKind::AgentPrompt {
                        step.prompt = step_prompt;
                    }
                }
            }
            ActiveModal::AutomationJobEditor => {
                let step_title = self.wf_step_title_input.read(cx).content().to_string();
                let step_prompt = self.wf_step_prompt_input.read(cx).content().to_string();
                if let Some(draft) = &mut self.state.automations.editor
                    && let Some(step) = draft
                        .follow_up_steps
                        .get_mut(draft.active_follow_up_step_index)
                {
                    step.title = step_title;
                    if step.kind == WorkflowStepKind::AgentPrompt {
                        step.prompt = step_prompt;
                    }
                }
            }
            ActiveModal::None
                if self.active_step_editor_target()
                    == Some(WorkflowStepEditorTarget::RunEditor) =>
            {
                let workspace = self
                    .wf_run_editor_workspace_input
                    .read(cx)
                    .content()
                    .to_string();
                let step_title = self.wf_step_title_input.read(cx).content().to_string();
                let step_prompt = self.wf_step_prompt_input.read(cx).content().to_string();
                let matched_project = self.resolve_project_name_for_workspace(&workspace);
                if let Some(draft) = &mut self.state.workflows.run_editor {
                    if workspace.trim() != draft.workspace_path.trim() {
                        draft.set_workspace(workspace, matched_project);
                    }
                    if let Some(step) = draft.steps.get_mut(draft.active_step_index) {
                        step.title = step_title;
                        if step.kind == WorkflowStepKind::AgentPrompt {
                            step.prompt = step_prompt;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn handle_wf_tpl_name_changed(&mut self, text: String, cx: &mut Context<Self>) {
        if !matches!(
            self.state.active_modal,
            ActiveModal::WorkflowTemplateEditor { .. }
        ) {
            return;
        }
        if self.state.workflows.template_editor.name != text {
            self.state.workflows.template_editor.name = text;
            self.state.workflows.template_editor.error = None;
            cx.notify();
        }
    }

    pub(crate) fn handle_wf_tpl_desc_changed(&mut self, text: String, cx: &mut Context<Self>) {
        if !matches!(
            self.state.active_modal,
            ActiveModal::WorkflowTemplateEditor { .. }
        ) {
            return;
        }
        if self.state.workflows.template_editor.description != text {
            self.state.workflows.template_editor.description = text;
            cx.notify();
        }
    }

    pub(crate) fn handle_wf_run_name_changed(&mut self, text: String, cx: &mut Context<Self>) {
        if !matches!(
            self.state.active_modal,
            ActiveModal::WorkflowRunLauncher { .. }
        ) {
            return;
        }
        if self.state.workflows.run_launcher.name != text {
            self.state.workflows.run_launcher.name = text;
            self.state.workflows.run_launcher.error = None;
            cx.notify();
        }
    }

    pub(crate) fn handle_wf_run_session_title_changed(
        &mut self,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            self.state.active_modal,
            ActiveModal::WorkflowRunLauncher { .. }
        ) {
            return;
        }
        if self.state.workflows.run_launcher.session_title != text {
            self.state.workflows.run_launcher.session_title = text;
            cx.notify();
        }
    }

    pub(crate) fn handle_wf_run_input_title_changed(
        &mut self,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            self.state.active_modal,
            ActiveModal::WorkflowRunLauncher { .. }
        ) {
            return;
        }
        if self.state.workflows.run_launcher.input_title != text {
            self.state.workflows.run_launcher.input_title = text;
            cx.notify();
        }
    }

    pub(crate) fn handle_wf_run_input_desc_changed(
        &mut self,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            self.state.active_modal,
            ActiveModal::WorkflowRunLauncher { .. }
        ) {
            return;
        }
        if self.state.workflows.run_launcher.input_description != text {
            self.state.workflows.run_launcher.input_description = text;
            cx.notify();
        }
    }

    pub(crate) fn handle_wf_step_title_changed(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(target) = self.active_step_editor_target() else {
            return;
        };
        let changed = match target {
            WorkflowStepEditorTarget::Template => {
                let d = &mut self.state.workflows.template_editor;
                d.steps.get_mut(d.active_step_index).is_some_and(|step| {
                    if step.title != text {
                        step.title = text;
                        true
                    } else {
                        false
                    }
                })
            }
            WorkflowStepEditorTarget::CustomRun => {
                let d = &mut self.state.workflows.run_launcher;
                d.custom_steps
                    .get_mut(d.active_custom_step_index)
                    .is_some_and(|step| {
                        if step.title != text {
                            step.title = text;
                            true
                        } else {
                            false
                        }
                    })
            }
            WorkflowStepEditorTarget::Attach => {
                self.state.workflows.attach.as_mut().is_some_and(|d| {
                    d.steps.get_mut(d.active_step_index).is_some_and(|step| {
                        if step.title != text {
                            step.title = text;
                            true
                        } else {
                            false
                        }
                    })
                })
            }
            WorkflowStepEditorTarget::RunEditor => {
                self.state.workflows.run_editor.as_mut().is_some_and(|d| {
                    if d.submitting {
                        return false;
                    }
                    d.steps.get_mut(d.active_step_index).is_some_and(|step| {
                        if step.title != text {
                            step.title = text;
                            d.error = None;
                            true
                        } else {
                            false
                        }
                    })
                })
            }
            WorkflowStepEditorTarget::AutomationFollowUp => {
                self.state.automations.editor.as_mut().is_some_and(|d| {
                    if d.submitting {
                        return false;
                    }
                    d.follow_up_steps
                        .get_mut(d.active_follow_up_step_index)
                        .is_some_and(|step| {
                            if step.title != text {
                                step.title = text;
                                d.error = None;
                                true
                            } else {
                                false
                            }
                        })
                })
            }
        };
        if changed {
            cx.notify();
        }
    }

    pub(crate) fn handle_wf_step_prompt_changed(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(target) = self.active_step_editor_target() else {
            return;
        };
        let changed = match target {
            WorkflowStepEditorTarget::Template => {
                let d = &mut self.state.workflows.template_editor;
                d.steps.get_mut(d.active_step_index).is_some_and(|step| {
                    if step.kind == WorkflowStepKind::AgentPrompt && step.prompt != text {
                        step.prompt = text;
                        d.error = None;
                        true
                    } else {
                        false
                    }
                })
            }
            WorkflowStepEditorTarget::CustomRun => {
                let d = &mut self.state.workflows.run_launcher;
                d.custom_steps
                    .get_mut(d.active_custom_step_index)
                    .is_some_and(|step| {
                        if step.kind == WorkflowStepKind::AgentPrompt && step.prompt != text {
                            step.prompt = text;
                            d.error = None;
                            true
                        } else {
                            false
                        }
                    })
            }
            WorkflowStepEditorTarget::Attach => {
                self.state.workflows.attach.as_mut().is_some_and(|d| {
                    d.steps.get_mut(d.active_step_index).is_some_and(|step| {
                        if step.kind == WorkflowStepKind::AgentPrompt && step.prompt != text {
                            step.prompt = text;
                            d.error = None;
                            true
                        } else {
                            false
                        }
                    })
                })
            }
            WorkflowStepEditorTarget::RunEditor => {
                self.state.workflows.run_editor.as_mut().is_some_and(|d| {
                    if d.submitting {
                        return false;
                    }
                    d.steps.get_mut(d.active_step_index).is_some_and(|step| {
                        if step.kind == WorkflowStepKind::AgentPrompt && step.prompt != text {
                            step.prompt = text;
                            d.error = None;
                            true
                        } else {
                            false
                        }
                    })
                })
            }
            WorkflowStepEditorTarget::AutomationFollowUp => {
                self.state.automations.editor.as_mut().is_some_and(|d| {
                    if d.submitting {
                        return false;
                    }
                    d.follow_up_steps
                        .get_mut(d.active_follow_up_step_index)
                        .is_some_and(|step| {
                            if step.kind == WorkflowStepKind::AgentPrompt && step.prompt != text {
                                step.prompt = text;
                                d.error = None;
                                true
                            } else {
                                false
                            }
                        })
                })
            }
        };
        if changed {
            cx.notify();
        }
    }

    // ---------- Step editor attachments & `@` workspace mentions (Stage 2E-2) ----------

    /// Returns `(steps, active_index, locked_prefix_len)` for a step editor
    /// target — the same triple rendered by `render_workflow_step_editor_section`.
    fn wf_step_editor_steps(
        &self,
        target: WorkflowStepEditorTarget,
    ) -> (&[WorkflowStepDraft], usize, usize) {
        match target {
            WorkflowStepEditorTarget::Template => (
                &self.state.workflows.template_editor.steps,
                self.state.workflows.template_editor.active_step_index,
                0,
            ),
            WorkflowStepEditorTarget::CustomRun => (
                &self.state.workflows.run_launcher.custom_steps,
                self.state.workflows.run_launcher.active_custom_step_index,
                0,
            ),
            WorkflowStepEditorTarget::Attach => match self.state.workflows.attach.as_ref() {
                Some(attach) => (&attach.steps, attach.active_step_index, 0),
                None => (&[], 0, 0),
            },
            WorkflowStepEditorTarget::RunEditor => match self.state.workflows.run_editor.as_ref() {
                Some(editor) => (
                    &editor.steps,
                    editor.active_step_index,
                    editor.locked_steps.len(),
                ),
                None => (&[], 0, 0),
            },
            WorkflowStepEditorTarget::AutomationFollowUp => {
                match self.state.automations.editor.as_ref() {
                    Some(editor) => (
                        &editor.follow_up_steps,
                        editor.active_follow_up_step_index,
                        0,
                    ),
                    None => (&[], 0, 0),
                }
            }
        }
    }

    /// Mutable access to the step draft at `step_idx` for `target`, honoring
    /// each editor's `submitting` guard.
    fn wf_step_draft_mut(
        &mut self,
        target: WorkflowStepEditorTarget,
        step_idx: usize,
    ) -> Option<&mut WorkflowStepDraft> {
        match target {
            WorkflowStepEditorTarget::Template => {
                self.state.workflows.template_editor.steps.get_mut(step_idx)
            }
            WorkflowStepEditorTarget::CustomRun => self
                .state
                .workflows
                .run_launcher
                .custom_steps
                .get_mut(step_idx),
            WorkflowStepEditorTarget::Attach => self
                .state
                .workflows
                .attach
                .as_mut()?
                .steps
                .get_mut(step_idx),
            WorkflowStepEditorTarget::RunEditor => {
                let ed = self.state.workflows.run_editor.as_mut()?;
                if ed.submitting {
                    return None;
                }
                ed.steps.get_mut(step_idx)
            }
            WorkflowStepEditorTarget::AutomationFollowUp => {
                let ed = self.state.automations.editor.as_mut()?;
                if ed.submitting {
                    return None;
                }
                ed.follow_up_steps.get_mut(step_idx)
            }
        }
    }

    /// `true` while the given step editor target has a submit/action in flight.
    fn wf_step_editor_submitting(&self, target: WorkflowStepEditorTarget) -> bool {
        if self.state.workflows.action_pending {
            return true;
        }
        match target {
            WorkflowStepEditorTarget::Template => self.state.workflows.template_editor.submitting,
            WorkflowStepEditorTarget::CustomRun => self.state.workflows.run_launcher.submitting,
            WorkflowStepEditorTarget::Attach => self.wf_attach_submit_in_flight,
            WorkflowStepEditorTarget::RunEditor => self
                .state
                .workflows
                .run_editor
                .as_ref()
                .is_some_and(|ed| ed.submitting),
            WorkflowStepEditorTarget::AutomationFollowUp => self
                .state
                .automations
                .editor
                .as_ref()
                .is_some_and(|ed| ed.submitting),
        }
    }

    /// Modal/run workspace that `New`/`NewSub` steps dispatch into — also the
    /// fallback for `Existing` steps whose target session cannot be resolved.
    fn wf_step_base_workspace(&self, target: WorkflowStepEditorTarget) -> String {
        match target {
            WorkflowStepEditorTarget::Template => {
                let name = self
                    .state
                    .workflows
                    .template_editor
                    .default_project_name
                    .trim();
                if !name.is_empty() {
                    let key = normalize_project_key(name);
                    let matched = collect_workflow_project_options(
                        &self.state.snapshot,
                        &self.state.synthetic_sessions,
                    )
                    .into_iter()
                    .find(|opt| normalize_project_key(&opt.project_name) == key);
                    if let Some(opt) = matched {
                        return opt.workspace_path;
                    }
                }
                composer_workspace_path(&self.state).unwrap_or_default()
            }
            WorkflowStepEditorTarget::CustomRun => self
                .state
                .workflows
                .run_launcher
                .workspace_path
                .trim()
                .to_string(),
            WorkflowStepEditorTarget::Attach => self
                .state
                .attach_run_target()
                .map(|target| target.workspace_path.to_string())
                .unwrap_or_default(),
            WorkflowStepEditorTarget::RunEditor => {
                // The core engine chains off the persisted run workspace, not
                // the possibly-dirty editor value.
                let persisted = self
                    .state
                    .workflows
                    .run_editor
                    .as_ref()
                    .and_then(|ed| {
                        self.state
                            .workflows
                            .runs
                            .iter()
                            .find(|run| run.id == ed.run_id)
                    })
                    .map(|run| run.workspace_path.trim().to_string());
                persisted
                    .or_else(|| {
                        self.state
                            .workflows
                            .run_editor
                            .as_ref()
                            .map(|ed| ed.workspace_path.trim().to_string())
                    })
                    .unwrap_or_default()
            }
            WorkflowStepEditorTarget::AutomationFollowUp => String::new(),
        }
    }

    /// Effective workspace for `@` mentions and workspace-attachment
    /// validation of the step at `step_idx` inside `target`'s editor:
    /// `Existing` resolves the target session's workspace, chained `Continue`
    /// inherits the running chain, and `New`/`NewSub` use the modal/run
    /// workspace (see `resolve_step_effective_workspace`).
    fn wf_step_effective_workspace(
        &self,
        target: WorkflowStepEditorTarget,
        step_idx: usize,
    ) -> Option<String> {
        let state = &self.state;
        let (prior, steps): (&[WorkflowStepDraft], &[WorkflowStepDraft]) = match target {
            WorkflowStepEditorTarget::RunEditor => {
                let ed = state.workflows.run_editor.as_ref()?;
                (&ed.locked_steps, &ed.steps)
            }
            _ => {
                let (steps, _, _) = self.wf_step_editor_steps(target);
                (&[][..], steps)
            }
        };
        let base = self.wf_step_base_workspace(target);
        let ws = resolve_step_effective_workspace(prior, steps, step_idx, &base, |sid| {
            find_session_workspace_path(state, sid)
        });
        let trimmed = ws.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    /// Resolves `(target, active_step_idx)` when the active step editor accepts
    /// `Full` uploads: mode is `Full`, the step is an `agent_prompt`, and no
    /// submit is in flight.
    fn wf_step_upload_target(&self) -> Option<(WorkflowStepEditorTarget, usize)> {
        let target = self.active_step_editor_target()?;
        if target.attachment_mode() != WorkflowStepAttachmentMode::Full {
            return None;
        }
        let (steps, idx, _) = self.wf_step_editor_steps(target);
        if !steps
            .get(idx)
            .is_some_and(|step| step.kind == WorkflowStepKind::AgentPrompt)
        {
            return None;
        }
        if self.wf_step_editor_submitting(target) {
            return None;
        }
        Some((target, idx))
    }

    /// Recomputes the step-editor `@` mention popup from the live prompt input
    /// cursor position. Dismisses (and releases key capture) unless the active
    /// step editor target supports attachments and the active step is an
    /// `agent_prompt`.
    pub(crate) fn sync_wf_step_mention_popup(&mut self, cx: &mut Context<Self>) {
        let target = self.active_step_editor_target();
        let supports_mention = target.is_some_and(|t| {
            t.attachment_mode() != WorkflowStepAttachmentMode::None
                && self
                    .wf_step_editor_steps(t)
                    .0
                    .get(self.wf_step_editor_steps(t).1)
                    .is_some_and(|step| step.kind == WorkflowStepKind::AgentPrompt)
        });
        let (content, cursor) = {
            let input = self.wf_step_prompt_input.read(cx);
            (input.content().to_string(), input.cursor_offset())
        };

        let mut fetch_seq: Option<u64> = None;
        let mut capture = false;
        {
            let popup = &mut self.state.workflows.step_attachment_ui.mention_popup;
            let query = if supports_mention {
                extract_active_at_mention_query(&content, cursor)
            } else {
                None
            };
            match query {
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
        self.wf_step_prompt_input.update(cx, |input, _cx| {
            input.set_popup_capture(capture);
        });
        if let Some(seq) = fetch_seq {
            self.fetch_wf_step_mention_files(seq, cx);
        }
        cx.notify();
    }

    /// Runs `list_workspace_files` on the background pool for the active step
    /// `@` query against the step's effective workspace; stale responses are
    /// dropped via `request_seq`.
    fn fetch_wf_step_mention_files(&mut self, seq: u64, cx: &mut Context<Self>) {
        let Some(target) = self.active_step_editor_target() else {
            return;
        };
        let (_, step_idx, _) = self.wf_step_editor_steps(target);
        let Some(workspace_path) = self.wf_step_effective_workspace(target, step_idx) else {
            let popup = &mut self.state.workflows.step_attachment_ui.mention_popup;
            if popup.request_seq == seq {
                popup.loading = false;
                popup.error = Some("Không có workspace hợp lệ để liệt kê tệp.".to_string());
            }
            cx.notify();
            return;
        };
        let query_text = self
            .state
            .workflows
            .step_attachment_ui
            .mention_popup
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
                let popup = &mut view.state.workflows.step_attachment_ui.mention_popup;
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

    /// Up/Down inside the step `@` popup (routed via prompt-input capture).
    pub(crate) fn handle_wf_step_mention_navigate(&mut self, delta: i32, cx: &mut Context<Self>) {
        self.state
            .workflows
            .step_attachment_ui
            .mention_popup
            .move_selection(delta);
        cx.notify();
    }

    /// Closes the step `@` popup and releases prompt-input key capture.
    pub(crate) fn dismiss_wf_step_mention_popup(&mut self, cx: &mut Context<Self>) {
        self.state
            .workflows
            .step_attachment_ui
            .mention_popup
            .dismiss();
        self.wf_step_prompt_input.update(cx, |input, _cx| {
            input.set_popup_capture(false);
        });
        cx.notify();
    }

    /// Enter/Tab/click inside the step `@` popup: replaces `@query` with
    /// `@relPath ` and attaches the workspace file to the active step.
    pub(crate) fn handle_wf_step_mention_confirm(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self
            .state
            .workflows
            .step_attachment_ui
            .mention_popup
            .query
            .clone();
        let entry = self
            .state
            .workflows
            .step_attachment_ui
            .mention_popup
            .selected_entry()
            .cloned();
        let (Some(query), Some(entry)) = (active, entry) else {
            self.dismiss_wf_step_mention_popup(cx);
            return;
        };

        let content = self.wf_step_prompt_input.read(cx).content().to_string();
        let (new_text, new_cursor) = apply_at_mention_selection(&content, &query, &entry.rel_path);
        let old_len = content.len();
        self.wf_step_prompt_input.update(cx, |input, cx| {
            input.replace_byte_range(0..old_len, &new_text, Some(new_cursor), cx);
        });

        if let Some(target) = self.active_step_editor_target() {
            let (_, step_idx, _) = self.wf_step_editor_steps(target);
            if let Some(step) = self.wf_step_draft_mut(target, step_idx)
                && step.kind == WorkflowStepKind::AgentPrompt
            {
                let att = workspace_attachment_for_entry(&entry);
                if let Err(err) = step.add_attachment(att) {
                    self.state.workflows.step_attachment_ui.error = Some(err.to_string());
                }
            }
        }

        self.dismiss_wf_step_mention_popup(cx);
        self.sync_protected_attachment_ids();
        cx.notify();
    }

    /// `@ Tệp` button: inserts `@` at the step prompt cursor (same boundary
    /// spacing rules as the main composer trigger).
    pub(crate) fn handle_wf_step_insert_at_trigger(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.active_step_editor_target() else {
            return;
        };
        if target.attachment_mode() == WorkflowStepAttachmentMode::None {
            return;
        }
        let (content, cursor) = {
            let input = self.wf_step_prompt_input.read(cx);
            (input.content().to_string(), input.cursor_offset())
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
        self.wf_step_prompt_input.update(cx, |input, cx| {
            input.replace_byte_range(cursor..cursor, &insertion, Some(new_cursor), cx);
        });
        let focus_handle = self.wf_step_prompt_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    /// `+ Tệp` / `📷 Ảnh` picker for the active step editor: opens the native
    /// file dialog and queues selections as draft uploads.
    pub(crate) fn handle_wf_step_pick_files(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.wf_step_upload_target().is_none() {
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
                Ok(Ok(Some(paths))) => view.queue_wf_step_uploads(paths, cx),
                Ok(Err(err)) => {
                    view.state.workflows.step_attachment_ui.error =
                        Some(format!("Không thể mở hộp thoại chọn tệp: {err}"));
                    cx.notify();
                }
                _ => {}
            });
        })
        .detach();
    }

    /// Queues picked/dropped local files for upload into the active step's
    /// attachments (`Full` mode only).
    fn queue_wf_step_uploads(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some((target, step_idx)) = self.wf_step_upload_target() else {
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
            self.queue_wf_step_upload(
                target,
                step_idx,
                file_name,
                WfStepUploadSource::File(path),
                cx,
            );
        }
    }

    /// Drag-and-drop of files onto the step prompt card.
    pub(crate) fn handle_wf_step_file_drop(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        match self
            .active_step_editor_target()
            .map(|target| target.attachment_mode())
        {
            Some(WorkflowStepAttachmentMode::Full) => self.queue_wf_step_uploads(paths, cx),
            Some(WorkflowStepAttachmentMode::WorkspaceOnly) => {
                self.state.workflows.step_attachment_ui.notice = Some(
                    "Template chỉ hỗ trợ đính kèm tệp @ trong workspace — kéo thả tệp sẽ không được tải lên."
                        .to_string(),
                );
                cx.notify();
            }
            _ => {}
        }
    }

    /// Clipboard image paste on `wf_step_prompt_input` (`Cmd+V` with image
    /// data). `WorkspaceOnly` surfaces a notice; `None` ignores silently.
    pub(crate) fn handle_wf_step_paste_image(
        &mut self,
        image: Image,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.active_step_editor_target() else {
            return;
        };
        let mode = target.attachment_mode();
        if mode == WorkflowStepAttachmentMode::None {
            return;
        }
        let file_name = match image.format {
            ImageFormat::Png => "clipboard-image.png",
            ImageFormat::Jpeg => "clipboard-image.jpg",
            ImageFormat::Webp => "clipboard-image.webp",
            ImageFormat::Gif => "clipboard-image.gif",
            _ => {
                self.state.workflows.step_attachment_ui.error = Some(
                    "Định dạng ảnh trong clipboard không được hỗ trợ (chỉ PNG/JPEG/WebP/GIF)."
                        .to_string(),
                );
                cx.notify();
                return;
            }
        };
        if mode == WorkflowStepAttachmentMode::WorkspaceOnly {
            self.state.workflows.step_attachment_ui.notice = Some(
                "Template chỉ hỗ trợ đính kèm tệp @ trong workspace — ảnh dán sẽ không được tải lên."
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let Some((_, step_idx)) = self.wf_step_upload_target() else {
            return;
        };
        self.queue_wf_step_upload(
            target,
            step_idx,
            file_name.to_string(),
            WfStepUploadSource::Bytes(image.bytes),
            cx,
        );
    }

    /// Reads (for files) + saves one upload as a `Draft` attachment on the
    /// background pool, then attaches it to the active step draft on success.
    fn queue_wf_step_upload(
        &mut self,
        target: WorkflowStepEditorTarget,
        step_idx: usize,
        file_name: String,
        source: WfStepUploadSource,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.settings_store.clone() else {
            self.state.workflows.step_attachment_ui.error =
                Some("Kho lưu trữ đính kèm không khả dụng.".to_string());
            cx.notify();
            return;
        };
        let at_capacity = self
            .wf_step_editor_steps(target)
            .0
            .get(step_idx)
            .is_some_and(|step| step.attachments.len() >= MAX_PROMPT_ATTACHMENTS);
        if at_capacity {
            self.state.workflows.step_attachment_ui.error =
                Some(AttachmentStateError::TooManyAttachments.to_string());
            cx.notify();
            return;
        }
        let ui = &mut self.state.workflows.step_attachment_ui;
        ui.uploading_count = ui.uploading_count.saturating_add(1);
        ui.error = None;
        ui.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let store = Arc::clone(&store);
                    let file_name = file_name.clone();
                    async move {
                        let bytes = match &source {
                            WfStepUploadSource::File(path) => {
                                let file = std::fs::File::open(path).map_err(|err| {
                                    format!("Không thể đọc tệp {:?}: {err}", path.display())
                                })?;
                                let mut buf = Vec::new();
                                file.take(MAX_IMAGE_ATTACHMENT_BYTES as u64 + 1)
                                    .read_to_end(&mut buf)
                                    .map_err(|err| {
                                        format!("Không thể đọc tệp {:?}: {err}", path.display())
                                    })?;
                                buf
                            }
                            WfStepUploadSource::Bytes(bytes) => bytes.clone(),
                        };
                        save_uploaded_attachment(&store, &file_name, &bytes, now_epoch_ms())
                            .map_err(|err| err.to_string())
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.workflows.step_attachment_ui.uploading_count = view
                    .state
                    .workflows
                    .step_attachment_ui
                    .uploading_count
                    .saturating_sub(1);
                match result {
                    Ok(rec) => {
                        let att = rec.attachment.clone();
                        let upload_id = att.id.clone();
                        let is_upload = att.kind == ATTACHMENT_KIND_UPLOAD;
                        let outcome = view
                            .wf_step_draft_mut(target, step_idx)
                            .map(|step| step.add_attachment(att));
                        match outcome {
                            Some(Ok(_)) => {
                                if is_upload && !upload_id.is_empty() {
                                    view.state
                                        .workflows
                                        .step_attachment_ui
                                        .created_draft_upload_ids
                                        .insert(upload_id);
                                }
                                view.sync_protected_attachment_ids();
                            }
                            Some(Err(err)) => {
                                view.state.workflows.step_attachment_ui.error =
                                    Some(err.to_string());
                                // The saved Draft is now unreferenced — clean it up.
                                view.cleanup_unreferenced_step_upload_ids(&[upload_id], cx);
                            }
                            None => {
                                view.cleanup_unreferenced_step_upload_ids(&[upload_id], cx);
                            }
                        }
                    }
                    Err(err) => {
                        view.state.workflows.step_attachment_ui.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `✕` on a step attachment chip: removes it and best-effort deletes the
    /// upload record only when it is tracked as a created draft AND no live
    /// holder / in-flight submit still references it.
    pub(crate) fn handle_wf_step_remove_attachment(
        &mut self,
        target: WorkflowStepEditorTarget,
        step_idx: usize,
        att_idx: usize,
        cx: &mut Context<Self>,
    ) {
        if self.wf_step_editor_submitting(target) {
            return;
        }
        let removed = self
            .wf_step_draft_mut(target, step_idx)
            .and_then(|step| step.remove_attachment(att_idx));
        let Some(att) = removed else {
            return;
        };
        if att.kind == ATTACHMENT_KIND_UPLOAD && !att.id.is_empty() {
            let id = att.id.clone();
            let tracked = self
                .state
                .workflows
                .step_attachment_ui
                .created_draft_upload_ids
                .contains(&id);
            if tracked {
                let referenced = self.state.referenced_attachment_upload_ids();
                let in_flight = self.state.workflows.in_flight_upload_ids.contains(&id);
                if !referenced.contains(&id) && !in_flight {
                    self.state
                        .workflows
                        .step_attachment_ui
                        .created_draft_upload_ids
                        .remove(&id);
                    self.cleanup_unreferenced_step_upload_ids(&[id], cx);
                }
            }
        }
        self.sync_protected_attachment_ids();
        cx.notify();
    }

    fn open_workflow_template_modal_with_draft(
        &mut self,
        draft: WorkflowTemplateEditorDraft,
        template_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.server_handle.is_none() || self.state.workflows.offline_unavailable {
            self.state.workflows.set_offline_unavailable(true);
            self.state.workflows.action_error = Some(workflow_offline_banner_text().to_string());
            cx.notify();
            return;
        }
        self.capture_previous_focus(window, cx);
        self.state.workflows.template_editor = draft;
        self.state.workflows.step_editor_collapsed = false;
        self.state
            .open_modal(ActiveModal::WorkflowTemplateEditor { template_id });
        self.sync_workflow_template_inputs_from_draft(cx);
        self.sync_workflow_step_inputs_to_active_step(cx);
        self.wf_modal_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
        let focus_handle = self.wf_tpl_name_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    pub(crate) fn open_workflow_template_modal(
        &mut self,
        template_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = template_id
            .as_deref()
            .and_then(|id| self.state.workflows.templates.iter().find(|t| t.id == id))
            .map(WorkflowTemplateEditorDraft::from_template)
            .unwrap_or_else(WorkflowTemplateEditorDraft::new_blank);
        self.open_workflow_template_modal_with_draft(draft, template_id, window, cx);
    }

    pub(crate) fn open_workflow_template_modal_from_attach(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.active_modal == ActiveModal::WorkflowAttachEditor {
            self.flush_workflow_modal_inputs_to_draft(cx);
            // Keep edited attach draft intact when transitioning to Save Template modal.
            self.state.workflows.attach_editor_backup = None;
        }
        let Some(attach) = self.state.workflows.attach.as_ref() else {
            return;
        };
        let draft = WorkflowTemplateEditorDraft::from_steps(&attach.title_label(), &attach.steps);
        self.open_workflow_template_modal_with_draft(draft, None, window, cx);
    }

    pub(crate) fn open_workflow_attach_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_workflow_attach_modal_with_draft(None, window, cx);
    }

    pub(crate) fn open_workflow_attach_modal_with_draft(
        &mut self,
        replacement: Option<WorkflowAttachDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.workflows.begin_attach_editor(replacement) {
            return;
        }
        let is_agent = self
            .state
            .workflows
            .attach
            .as_ref()
            .and_then(|attach| attach.steps.get(attach.active_step_index))
            .is_some_and(|step| step.kind == WorkflowStepKind::AgentPrompt);
        self.capture_previous_focus(window, cx);
        self.state.open_modal(ActiveModal::WorkflowAttachEditor);
        self.sync_workflow_step_inputs_to_active_step(cx);
        self.sync_composer_state(cx);
        self.wf_modal_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
        let focus_handle = if is_agent {
            self.wf_step_prompt_input.read(cx).focus_handle().clone()
        } else {
            self.wf_step_title_input.read(cx).focus_handle().clone()
        };
        window.focus(&focus_handle);
        cx.notify();
    }

    fn save_workflow_attach_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_workflow_modal_inputs_to_draft(cx);
        if self.state.workflows.commit_attach_editor().is_err() {
            cx.notify();
            return;
        }
        self.close_active_modal(window, cx);
    }

    fn quick_run_workflow_attach_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wf_attach_submit_in_flight
            || self.state.workflows.action_pending
            || is_workflow_attach_disabled(&self.state)
        {
            return;
        }
        self.flush_workflow_modal_inputs_to_draft(cx);
        if self.state.workflows.commit_attach_editor().is_err() {
            cx.notify();
            return;
        }
        self.close_active_modal_without_focus(cx);
        self.submit_attach_run(String::new(), window, cx);
    }

    pub(crate) fn open_workflow_run_modal(
        &mut self,
        template_id: Option<String>,
        attach_session_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.server_handle.is_none() || self.state.workflows.offline_unavailable {
            self.state.workflows.set_offline_unavailable(true);
            self.state.workflows.action_error = Some(workflow_offline_banner_text().to_string());
            cx.notify();
            return;
        }
        self.capture_previous_focus(window, cx);
        let draft = WorkflowRunLauncherDraft::from_context(
            &self.state.workflows.templates,
            &self.state.snapshot,
            template_id.as_deref(),
            attach_session_id.as_deref(),
            self.state.selected_project.as_deref(),
        );
        self.state.workflows.run_launcher = draft;
        self.state.workflows.step_editor_collapsed = false;
        self.state.open_modal(ActiveModal::WorkflowRunLauncher {
            template_id,
            attach_session_id,
        });
        self.sync_workflow_run_inputs_from_draft(cx);
        self.sync_workflow_step_inputs_to_active_step(cx);
        self.wf_modal_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
        let focus_handle = self.wf_run_name_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    pub(crate) fn handle_wf_escape_or_close_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Escape priority: independent image lightbox -> step `@` mention
        // popup -> Extensions delete/modal -> active modal -> run editor -> blur input.
        if self.state.image_lightbox.is_some() {
            self.close_image_lightbox(window, cx);
            return;
        }
        if self
            .state
            .workflows
            .step_attachment_ui
            .mention_popup
            .should_capture_keys()
        {
            self.dismiss_wf_step_mention_popup(cx);
            return;
        }
        if self.state.chat_view_mode == ChatViewMode::Extensions {
            if self.state.extensions.pending_delete.is_some() {
                self.state.extensions.pending_delete = None;
                window.focus(&self.focus_handle);
                cx.notify();
                return;
            }
            if self.state.extensions.active_modal
                != crate::extensions_state::ExtensionsModalKind::None
            {
                self.state.extensions.close_modal();
                window.focus(&self.focus_handle);
                cx.notify();
                return;
            }
        }
        if self.state.active_modal != ActiveModal::None {
            self.close_active_modal(window, cx);
        } else if self.active_step_editor_target() == Some(WorkflowStepEditorTarget::RunEditor) {
            self.handle_wf_run_editor_cancel(window, cx);
        } else {
            window.focus(&self.focus_handle);
            cx.notify();
        }
    }

    pub(crate) fn handle_wf_run_editor_open(
        &mut self,
        run: &WorkflowRun,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.server_handle.is_none() || self.state.workflows.offline_unavailable {
            self.state.workflows.set_offline_unavailable(true);
            self.state.workflows.action_error = Some(workflow_offline_banner_text().to_string());
            cx.notify();
            return;
        }
        if self.state.workflows.action_pending {
            return;
        }
        if self
            .state
            .workflows
            .run_editor
            .as_ref()
            .is_none_or(|ed| ed.run_id != run.id)
        {
            if !self.state.workflows.open_run_editor(run) {
                return;
            }
            let ws = self
                .state
                .workflows
                .run_editor
                .as_ref()
                .map(|ed| ed.workspace_path.clone())
                .unwrap_or_default();
            self.wf_run_editor_workspace_input
                .update(cx, |input, cx| input.restore_text(ws, cx));
            self.sync_workflow_step_inputs_to_active_step(cx);
        }

        let focus_handle = match self.state.workflows.run_editor.as_ref() {
            Some(ed) => match ed.steps.get(ed.active_step_index) {
                Some(step) if step.kind == WorkflowStepKind::AgentPrompt => {
                    self.wf_step_prompt_input.read(cx).focus_handle().clone()
                }
                Some(_) => self.wf_step_title_input.read(cx).focus_handle().clone(),
                None => self
                    .wf_run_editor_workspace_input
                    .read(cx)
                    .focus_handle()
                    .clone(),
            },
            None => self.focus_handle.clone(),
        };
        window.focus(&focus_handle);
        cx.notify();
    }

    pub(crate) fn handle_wf_run_editor_cancel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .state
            .workflows
            .run_editor
            .as_ref()
            .is_some_and(|ed| ed.submitting)
        {
            return;
        }
        if self.state.workflows.run_editor.is_none() {
            return;
        }
        self.state.workflows.close_run_editor();
        self.cleanup_step_attachment_draft_uploads(cx);
        self.wf_run_editor_workspace_input
            .update(cx, |input, cx| input.restore_text(String::new(), cx));
        if self.state.active_modal == ActiveModal::None {
            self.wf_step_title_input
                .update(cx, |input, cx| input.restore_text(String::new(), cx));
            self.wf_step_prompt_input
                .update(cx, |input, cx| input.restore_text(String::new(), cx));
        }
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn handle_wf_run_editor_workspace_changed(
        &mut self,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if self.active_step_editor_target() != Some(WorkflowStepEditorTarget::RunEditor) {
            return;
        }
        if self
            .state
            .workflows
            .run_editor
            .as_ref()
            .is_none_or(|ed| ed.submitting || ed.workspace_path.trim() == text.trim())
        {
            return;
        }
        let matched_project = self.resolve_project_name_for_workspace(&text);
        if let Some(ed) = self.state.workflows.run_editor.as_mut() {
            ed.set_workspace(text, matched_project);
            self.dismiss_wf_step_mention_popup(cx);
            cx.notify();
        }
    }

    fn handle_wf_run_editor_select_project(
        &mut self,
        project_name: String,
        workspace_path: String,
        cx: &mut Context<Self>,
    ) {
        if self.state.workflows.action_pending
            || self
                .state
                .workflows
                .run_editor
                .as_ref()
                .is_none_or(|ed| ed.submitting)
        {
            return;
        }
        if let Some(ed) = self.state.workflows.run_editor.as_mut() {
            ed.set_workspace(workspace_path.clone(), project_name);
        }
        self.wf_run_editor_workspace_input
            .update(cx, |input, cx| input.restore_text(workspace_path, cx));
        self.dismiss_wf_step_mention_popup(cx);
        cx.notify();
    }

    fn handle_wf_run_editor_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.workflows.offline_unavailable || self.state.workflows.action_pending {
            return;
        }
        if self
            .state
            .workflows
            .run_editor
            .as_ref()
            .is_none_or(|ed| ed.submitting)
        {
            return;
        }
        self.flush_workflow_modal_inputs_to_draft(cx);

        let Some(editor) = self.state.workflows.run_editor.as_ref() else {
            return;
        };
        let run_id = editor.run_id.clone();
        let Some(run) = self
            .state
            .workflows
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .cloned()
        else {
            self.state.workflows.close_run_editor();
            self.wf_run_editor_workspace_input
                .update(cx, |input, cx| input.restore_text(String::new(), cx));
            window.focus(&self.focus_handle);
            cx.notify();
            return;
        };

        let steps = match editor.build_steps() {
            Ok(steps) => steps,
            Err(err_msg) => {
                if let Some(ed) = self.state.workflows.run_editor.as_mut() {
                    ed.error = Some(err_msg);
                }
                cx.notify();
                return;
            }
        };

        let workspace_changed = editor.is_workspace_dirty(&run);
        let save_plan = run_editor_save_plan(workspace_changed);
        let project_input = if workspace_changed {
            let ws = editor.workspace_path.trim().to_string();
            if ws.is_empty() {
                if let Some(ed) = self.state.workflows.run_editor.as_mut() {
                    ed.error = Some(
                        "Vui lòng chọn hoặc nhập đường dẫn thư mục dự án (workspace).".to_string(),
                    );
                }
                cx.notify();
                return;
            }
            Some(UpdateRunProjectInput {
                workspace_path: ws,
                project_name: editor.project_name.trim().to_string(),
                node_id: run.node_id.clone(),
            })
        } else {
            None
        };

        let Some(engine) = self.server_handle.as_ref().map(|h| h.workflow_engine()) else {
            apply_workflow_engine_availability(&mut self.state.workflows, false);
            if let Some(ed) = self.state.workflows.run_editor.as_mut() {
                ed.error = Some(workflow_offline_banner_text().to_string());
            }
            cx.notify();
            return;
        };

        if let Some(ed) = self.state.workflows.run_editor.as_mut() {
            ed.submitting = true;
            ed.error = None;
        }
        self.state.workflows.action_pending = true;
        // Protect step-editor draft uploads until `update_run_steps` binds
        // them to the run (or fails and the drafts stay editable).
        let in_flight_upload_ids: Vec<String> = self
            .state
            .workflows
            .run_editor
            .as_ref()
            .map(|ed| {
                ed.steps
                    .iter()
                    .flat_map(|step| step.attachments.iter())
                    .filter(|att| att.kind == ATTACHMENT_KIND_UPLOAD && !att.id.is_empty())
                    .map(|att| att.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        self.state
            .workflows
            .in_flight_upload_ids
            .extend(in_flight_upload_ids.iter().cloned());
        self.sync_protected_attachment_ids();
        self.workflow_refresh_generation = self.workflow_refresh_generation.saturating_add(1);
        cx.notify();

        let now_ms = now_epoch_ms();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    execute_run_editor_save_blocking(
                        &engine,
                        &run_id,
                        steps,
                        &save_plan,
                        project_input,
                        now_ms,
                    )
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                view.state.workflows.action_pending = false;
                if let Some(ed) = view.state.workflows.run_editor.as_mut() {
                    ed.submitting = false;
                }
                for id in &in_flight_upload_ids {
                    view.state.workflows.in_flight_upload_ids.remove(id);
                }
                match outcome {
                    RunEditorSaveOutcome::Saved {
                        run_id,
                        templates,
                        runs,
                    } => {
                        view.workflow_refresh_generation =
                            view.workflow_refresh_generation.saturating_add(1);
                        view.apply_replaced_workflows(templates, runs, cx);
                        view.state.workflows.close_run_editor();
                        // Submitted step drafts are Bound now — stop tracking
                        // them, then sweep any remaining unreferenced drafts.
                        view.state
                            .workflows
                            .step_attachment_ui
                            .created_draft_upload_ids
                            .retain(|id| !in_flight_upload_ids.contains(id));
                        view.cleanup_step_attachment_draft_uploads(cx);
                        view.state.workflows.select_run(Some(run_id));
                        view.wf_run_editor_workspace_input
                            .update(cx, |input, cx| input.restore_text(String::new(), cx));
                        if view.state.active_modal == ActiveModal::None {
                            view.wf_step_title_input
                                .update(cx, |input, cx| input.restore_text(String::new(), cx));
                            view.wf_step_prompt_input
                                .update(cx, |input, cx| input.restore_text(String::new(), cx));
                        }
                        view.sync_workflow_checkpoint_note_input(cx);
                        view.sync_composer_state(cx);
                        if view.state.active_modal == ActiveModal::None {
                            window.focus(&view.focus_handle);
                        }
                    }
                    RunEditorSaveOutcome::StepsFailed { error } => {
                        let msg = format_workflow_error(&error);
                        let should_refresh = should_refresh_workflows_on_error(&error);
                        if let Some(ed) = view.state.workflows.run_editor.as_mut() {
                            ed.error = Some(msg);
                        } else {
                            view.state.workflows.action_error = Some(msg);
                        }
                        if should_refresh {
                            view.refresh_workflows_from_engine(cx);
                        }
                    }
                    RunEditorSaveOutcome::ProjectFailedAfterStepsSaved {
                        error,
                        saved_run,
                        templates,
                        runs,
                    } => {
                        let msg = format_workflow_error(&error);
                        let should_refresh = should_refresh_workflows_on_error(&error);
                        // Steps were persisted — their uploads are Bound.
                        view.state
                            .workflows
                            .step_attachment_ui
                            .created_draft_upload_ids
                            .retain(|id| !in_flight_upload_ids.contains(id));
                        if let Some(saved) = saved_run.as_deref()
                            && let Some(ed) = view.state.workflows.run_editor.as_mut()
                        {
                            ed.sync_steps_from_saved_run(saved);
                        }
                        if let (Some(templates), Some(runs)) = (templates, runs) {
                            view.workflow_refresh_generation =
                                view.workflow_refresh_generation.saturating_add(1);
                            view.apply_replaced_workflows(templates, runs, cx);
                            view.sync_workflow_checkpoint_note_input(cx);
                            view.sync_composer_state(cx);
                        } else if should_refresh {
                            view.refresh_workflows_from_engine(cx);
                        }
                        if let Some(ed) = view.state.workflows.run_editor.as_mut() {
                            ed.error = Some(msg);
                            view.sync_workflow_step_inputs_to_active_step(cx);
                        } else {
                            view.state.workflows.action_error = Some(msg);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_wf_step_select(
        &mut self,
        target: WorkflowStepEditorTarget,
        idx: usize,
        cx: &mut Context<Self>,
    ) {
        if target == WorkflowStepEditorTarget::RunEditor
            && self
                .state
                .workflows
                .run_editor
                .as_ref()
                .is_some_and(|ed| ed.submitting)
        {
            return;
        }
        self.flush_workflow_modal_inputs_to_draft(cx);
        let current_active = self.wf_step_editor_steps(target).1;
        if current_active == idx && !self.state.workflows.step_editor_collapsed {
            self.state.workflows.step_editor_collapsed = true;
            cx.notify();
            return;
        }
        match target {
            WorkflowStepEditorTarget::Template => {
                if idx < self.state.workflows.template_editor.steps.len() {
                    self.state.workflows.template_editor.active_step_index = idx;
                }
            }
            WorkflowStepEditorTarget::CustomRun => {
                if idx < self.state.workflows.run_launcher.custom_steps.len() {
                    self.state.workflows.run_launcher.active_custom_step_index = idx;
                }
            }
            WorkflowStepEditorTarget::Attach => {
                if let Some(attach) = &mut self.state.workflows.attach
                    && idx < attach.steps.len()
                {
                    attach.active_step_index = idx;
                }
            }
            WorkflowStepEditorTarget::RunEditor => {
                if let Some(ed) = &mut self.state.workflows.run_editor
                    && idx < ed.steps.len()
                {
                    ed.active_step_index = idx;
                }
            }
            WorkflowStepEditorTarget::AutomationFollowUp => {
                if let Some(ed) = &mut self.state.automations.editor {
                    ed.select_follow_up_step(idx);
                }
            }
        }
        self.state.workflows.step_editor_collapsed = false;
        self.sync_workflow_step_inputs_to_active_step(cx);
        cx.notify();
    }

    fn handle_wf_step_add(
        &mut self,
        target: WorkflowStepEditorTarget,
        kind: WorkflowStepKind,
        session_mode: WorkflowSessionMode,
        cx: &mut Context<Self>,
    ) {
        if target == WorkflowStepEditorTarget::RunEditor
            && self
                .state
                .workflows
                .run_editor
                .as_ref()
                .is_some_and(|ed| ed.submitting)
        {
            return;
        }
        self.flush_workflow_modal_inputs_to_draft(cx);
        match target {
            WorkflowStepEditorTarget::Template => {
                self.state
                    .workflows
                    .template_editor
                    .add_step_with_mode(kind, session_mode);
            }
            WorkflowStepEditorTarget::CustomRun => {
                self.state
                    .workflows
                    .run_launcher
                    .add_custom_step_with_mode(kind, session_mode);
            }
            WorkflowStepEditorTarget::Attach => {
                if let Some(attach) = &mut self.state.workflows.attach {
                    attach.add_step_with_mode(kind, session_mode);
                }
            }
            WorkflowStepEditorTarget::RunEditor => {
                if let Some(ed) = &mut self.state.workflows.run_editor {
                    ed.add_step_with_mode(kind, session_mode);
                }
            }
            WorkflowStepEditorTarget::AutomationFollowUp => {
                if let Some(ed) = &mut self.state.automations.editor {
                    ed.add_follow_up_step_with_mode(kind, session_mode);
                }
            }
        }
        self.state.workflows.step_editor_collapsed = false;
        self.sync_workflow_step_inputs_to_active_step(cx);
        cx.notify();
    }

    fn handle_wf_step_remove(
        &mut self,
        target: WorkflowStepEditorTarget,
        idx: usize,
        cx: &mut Context<Self>,
    ) {
        if target == WorkflowStepEditorTarget::RunEditor
            && self
                .state
                .workflows
                .run_editor
                .as_ref()
                .is_some_and(|ed| ed.submitting)
        {
            return;
        }
        self.flush_workflow_modal_inputs_to_draft(cx);
        let removed = match target {
            WorkflowStepEditorTarget::Template => {
                self.state.workflows.template_editor.remove_step(idx)
            }
            WorkflowStepEditorTarget::CustomRun => {
                self.state.workflows.run_launcher.remove_custom_step(idx)
            }
            WorkflowStepEditorTarget::Attach => self
                .state
                .workflows
                .attach
                .as_mut()
                .is_some_and(|attach| attach.remove_step(idx)),
            WorkflowStepEditorTarget::RunEditor => self
                .state
                .workflows
                .run_editor
                .as_mut()
                .is_some_and(|ed| ed.remove_step(idx)),
            WorkflowStepEditorTarget::AutomationFollowUp => self
                .state
                .automations
                .editor
                .as_mut()
                .is_some_and(|ed| ed.remove_follow_up_step(idx)),
        };
        if removed {
            self.sync_workflow_step_inputs_to_active_step(cx);
            cx.notify();
        }
    }

    fn handle_wf_step_move(
        &mut self,
        target: WorkflowStepEditorTarget,
        idx: usize,
        up: bool,
        cx: &mut Context<Self>,
    ) {
        if target == WorkflowStepEditorTarget::RunEditor
            && self
                .state
                .workflows
                .run_editor
                .as_ref()
                .is_some_and(|ed| ed.submitting)
        {
            return;
        }
        self.flush_workflow_modal_inputs_to_draft(cx);
        let moved = match (target, up) {
            (WorkflowStepEditorTarget::Template, true) => {
                self.state.workflows.template_editor.move_step_up(idx)
            }
            (WorkflowStepEditorTarget::Template, false) => {
                self.state.workflows.template_editor.move_step_down(idx)
            }
            (WorkflowStepEditorTarget::CustomRun, true) => {
                self.state.workflows.run_launcher.move_custom_step_up(idx)
            }
            (WorkflowStepEditorTarget::CustomRun, false) => {
                self.state.workflows.run_launcher.move_custom_step_down(idx)
            }
            (WorkflowStepEditorTarget::Attach, true) => self
                .state
                .workflows
                .attach
                .as_mut()
                .is_some_and(|attach| attach.move_step_up(idx)),
            (WorkflowStepEditorTarget::Attach, false) => self
                .state
                .workflows
                .attach
                .as_mut()
                .is_some_and(|attach| attach.move_step_down(idx)),
            (WorkflowStepEditorTarget::RunEditor, true) => self
                .state
                .workflows
                .run_editor
                .as_mut()
                .is_some_and(|ed| ed.move_step_up(idx)),
            (WorkflowStepEditorTarget::RunEditor, false) => self
                .state
                .workflows
                .run_editor
                .as_mut()
                .is_some_and(|ed| ed.move_step_down(idx)),
            (WorkflowStepEditorTarget::AutomationFollowUp, dir) => self
                .state
                .automations
                .editor
                .as_mut()
                .is_some_and(|ed| ed.move_follow_up_step(idx, dir)),
        };
        if moved {
            self.sync_workflow_step_inputs_to_active_step(cx);
            cx.notify();
        }
    }

    fn handle_wf_step_insert_var(
        &mut self,
        target: WorkflowStepEditorTarget,
        step_idx: usize,
        token: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target == WorkflowStepEditorTarget::RunEditor
            && self
                .state
                .workflows
                .run_editor
                .as_ref()
                .is_some_and(|ed| ed.submitting)
        {
            return;
        }
        self.flush_workflow_modal_inputs_to_draft(cx);
        let updated = match target {
            WorkflowStepEditorTarget::Template => self
                .state
                .workflows
                .template_editor
                .insert_variable(step_idx, token),
            WorkflowStepEditorTarget::CustomRun => self
                .state
                .workflows
                .run_launcher
                .insert_custom_variable(step_idx, token),
            WorkflowStepEditorTarget::Attach => self
                .state
                .workflows
                .attach
                .as_mut()
                .is_some_and(|attach| attach.insert_variable(step_idx, token)),
            WorkflowStepEditorTarget::RunEditor => self
                .state
                .workflows
                .run_editor
                .as_mut()
                .is_some_and(|ed| ed.insert_variable(step_idx, token)),
            WorkflowStepEditorTarget::AutomationFollowUp => self
                .state
                .automations
                .editor
                .as_mut()
                .is_some_and(|ed| ed.insert_follow_up_step_variable(step_idx, token)),
        };
        if updated {
            self.sync_workflow_step_inputs_to_active_step(cx);
            let focus = self.wf_step_prompt_input.read(cx).focus_handle().clone();
            window.focus(&focus);
            cx.notify();
        }
    }

    fn handle_wf_step_set_mode(
        &mut self,
        target: WorkflowStepEditorTarget,
        step_idx: usize,
        mode: WorkflowSessionMode,
        cx: &mut Context<Self>,
    ) {
        if target == WorkflowStepEditorTarget::RunEditor
            && self
                .state
                .workflows
                .run_editor
                .as_ref()
                .is_some_and(|ed| ed.submitting)
        {
            return;
        }
        let updated = match target {
            WorkflowStepEditorTarget::Template => self
                .state
                .workflows
                .template_editor
                .steps
                .get_mut(step_idx)
                .is_some_and(|step| {
                    if step.kind == WorkflowStepKind::AgentPrompt {
                        step.session_mode = mode;
                        true
                    } else {
                        false
                    }
                }),
            WorkflowStepEditorTarget::CustomRun => self
                .state
                .workflows
                .run_launcher
                .custom_steps
                .get_mut(step_idx)
                .is_some_and(|step| {
                    if step.kind == WorkflowStepKind::AgentPrompt {
                        step.session_mode = mode;
                        true
                    } else {
                        false
                    }
                }),
            WorkflowStepEditorTarget::Attach => self
                .state
                .workflows
                .attach
                .as_mut()
                .is_some_and(|attach| attach.set_step_mode(step_idx, mode)),
            WorkflowStepEditorTarget::RunEditor => self
                .state
                .workflows
                .run_editor
                .as_mut()
                .is_some_and(|ed| ed.set_step_mode(step_idx, mode)),
            WorkflowStepEditorTarget::AutomationFollowUp => self
                .state
                .automations
                .editor
                .as_mut()
                .is_some_and(|ed| ed.set_follow_up_step_mode(step_idx, mode)),
        };
        if updated {
            // Session-mode changes can move the effective `@` workspace —
            // drop stale mention suggestions (spec §4.2.3).
            self.dismiss_wf_step_mention_popup(cx);
            cx.notify();
        }
    }

    fn handle_wf_step_set_target_session(
        &mut self,
        target: WorkflowStepEditorTarget,
        step_idx: usize,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        if target == WorkflowStepEditorTarget::RunEditor
            && self
                .state
                .workflows
                .run_editor
                .as_ref()
                .is_some_and(|ed| ed.submitting)
        {
            return;
        }
        let updated = match target {
            WorkflowStepEditorTarget::Attach => self
                .state
                .workflows
                .attach
                .as_mut()
                .is_some_and(|attach| attach.set_target_session(step_idx, &session_id)),
            WorkflowStepEditorTarget::RunEditor => self
                .state
                .workflows
                .run_editor
                .as_mut()
                .is_some_and(|ed| ed.set_target_session(step_idx, &session_id)),
            WorkflowStepEditorTarget::AutomationFollowUp => self
                .state
                .automations
                .editor
                .as_mut()
                .is_some_and(|ed| ed.set_follow_up_step_target_session(step_idx, &session_id)),
            WorkflowStepEditorTarget::Template | WorkflowStepEditorTarget::CustomRun => false,
        };
        if updated {
            // Target-session changes move the effective `@` workspace.
            self.dismiss_wf_step_mention_popup(cx);
            cx.notify();
        }
    }

    fn handle_wf_step_set_script(
        &mut self,
        target: WorkflowStepEditorTarget,
        step_idx: usize,
        script_id: String,
        script_command: String,
        timeout_secs: u64,
        cx: &mut Context<Self>,
    ) {
        let step = match target {
            WorkflowStepEditorTarget::Template => {
                self.state.workflows.template_editor.steps.get_mut(step_idx)
            }
            WorkflowStepEditorTarget::CustomRun => self
                .state
                .workflows
                .run_launcher
                .custom_steps
                .get_mut(step_idx),
            WorkflowStepEditorTarget::Attach => self
                .state
                .workflows
                .attach
                .as_mut()
                .and_then(|a| a.steps.get_mut(step_idx)),
            WorkflowStepEditorTarget::RunEditor => self
                .state
                .workflows
                .run_editor
                .as_mut()
                .and_then(|e| e.steps.get_mut(step_idx)),
            WorkflowStepEditorTarget::AutomationFollowUp => self
                .state
                .automations
                .editor
                .as_mut()
                .and_then(|e| e.follow_up_steps.get_mut(step_idx)),
        };
        if let Some(step) = step {
            step.script_id = script_id;
            step.script_command = script_command;
            step.script_timeout_secs = Some(timeout_secs);
            cx.notify();
        }
    }

    fn handle_wf_step_set_model(
        &mut self,
        target: WorkflowStepEditorTarget,
        step_idx: usize,
        model: String,
        cx: &mut Context<Self>,
    ) {
        if target == WorkflowStepEditorTarget::RunEditor
            && self
                .state
                .workflows
                .run_editor
                .as_ref()
                .is_some_and(|ed| ed.submitting)
        {
            return;
        }
        let step = match target {
            WorkflowStepEditorTarget::Template => {
                self.state.workflows.template_editor.steps.get_mut(step_idx)
            }
            WorkflowStepEditorTarget::CustomRun => self
                .state
                .workflows
                .run_launcher
                .custom_steps
                .get_mut(step_idx),
            WorkflowStepEditorTarget::Attach => {
                if let Some(attach) = &mut self.state.workflows.attach {
                    attach.error = None;
                    attach.steps.get_mut(step_idx)
                } else {
                    None
                }
            }
            WorkflowStepEditorTarget::RunEditor => {
                if let Some(ed) = &mut self.state.workflows.run_editor {
                    ed.error = None;
                    ed.steps.get_mut(step_idx)
                } else {
                    None
                }
            }
            WorkflowStepEditorTarget::AutomationFollowUp => {
                if let Some(ed) = &mut self.state.automations.editor {
                    ed.error = None;
                    ed.follow_up_steps.get_mut(step_idx)
                } else {
                    None
                }
            }
        };
        if let Some(step) = step
            && step.kind == WorkflowStepKind::AgentPrompt
        {
            step.model = model;
            cx.notify();
        }
    }

    fn run_workflow_engine_action<F>(
        &mut self,
        action: F,
        on_success: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        on_error: impl FnOnce(&mut Self, String, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce(&WorkflowEngine, i64) -> Result<(), WorkflowError> + Send + 'static,
    {
        if self.state.workflows.action_pending {
            return;
        }
        let Some(engine) = self.server_handle.as_ref().map(|h| h.workflow_engine()) else {
            apply_workflow_engine_availability(&mut self.state.workflows, false);
            on_error(self, workflow_offline_banner_text().to_string(), cx);
            cx.notify();
            return;
        };

        apply_workflow_engine_availability(&mut self.state.workflows, true);
        self.state.workflows.action_pending = true;
        self.state.workflows.action_error = None;
        self.workflow_refresh_generation = self.workflow_refresh_generation.saturating_add(1);
        cx.notify();

        let now_ms = now_epoch_ms();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { execute_workflow_action_blocking(&engine, now_ms, action) })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.workflows.action_pending = false;
                match result {
                    Ok((templates, runs)) => {
                        view.workflow_refresh_generation =
                            view.workflow_refresh_generation.saturating_add(1);
                        view.apply_replaced_workflows(templates, runs, cx);
                        view.sync_workflow_checkpoint_note_input(cx);
                        view.sync_composer_state(cx);
                        on_success(view, cx);
                    }
                    Err(err) => {
                        let msg = format_workflow_error(&err);
                        let should_refresh = should_refresh_workflows_on_error(&err);
                        on_error(view, msg, cx);
                        if should_refresh {
                            view.refresh_workflows_from_engine(cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_workflow_template_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.workflows.template_editor.submitting || self.state.workflows.action_pending {
            return;
        }
        self.flush_workflow_modal_inputs_to_draft(cx);
        let input = match self.state.workflows.template_editor.build_template_input() {
            Ok(input) => input,
            Err(err_msg) => {
                self.state.workflows.template_editor.error = Some(err_msg);
                cx.notify();
                return;
            }
        };
        let Some(engine) = self.server_handle.as_ref().map(|h| h.workflow_engine()) else {
            apply_workflow_engine_availability(&mut self.state.workflows, false);
            self.state.workflows.template_editor.error =
                Some(workflow_offline_banner_text().to_string());
            cx.notify();
            return;
        };

        let editing_id = self
            .state
            .workflows
            .template_editor
            .editing_template_id
            .clone();
        self.state.workflows.template_editor.submitting = true;
        self.state.workflows.template_editor.error = None;
        self.state.workflows.action_pending = true;
        self.workflow_refresh_generation = self.workflow_refresh_generation.saturating_add(1);
        cx.notify();

        let now_ms = now_epoch_ms();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let saved_id = match editing_id {
                        Some(id) => engine.update_template(&id, input, now_ms)?.id,
                        None => engine.create_template(input, now_ms)?.id,
                    };
                    let templates = engine.list_templates()?;
                    let runs = engine.list_runs_for_state(MAX_FINISHED_WORKFLOW_RUNS_IN_STATE)?;
                    Ok::<_, WorkflowError>((saved_id, templates, runs))
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                view.state.workflows.template_editor.submitting = false;
                view.state.workflows.action_pending = false;
                match result {
                    Ok((saved_id, templates, runs)) => {
                        view.workflow_refresh_generation =
                            view.workflow_refresh_generation.saturating_add(1);
                        view.apply_replaced_workflows(templates, runs, cx);
                        view.state.workflows.select_template(Some(saved_id));
                        view.sync_composer_state(cx);
                        if should_close_workflow_modal_on_submit(&view.state.active_modal, true) {
                            view.close_active_modal(window, cx);
                        }
                    }
                    Err(err) => {
                        view.state.workflows.template_editor.error =
                            Some(format_workflow_error(&err));
                        if should_refresh_workflows_on_error(&err) {
                            view.refresh_workflows_from_engine(cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_workflow_run_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.workflows.run_launcher.submitting || self.state.workflows.action_pending {
            return;
        }
        self.flush_workflow_modal_inputs_to_draft(cx);
        let input = match self
            .state
            .workflows
            .run_launcher
            .build_start_run_input(&self.state.workflows.templates)
        {
            Ok(input) => input,
            Err(err_msg) => {
                self.state.workflows.run_launcher.error = Some(err_msg);
                cx.notify();
                return;
            }
        };
        let Some(engine) = self.server_handle.as_ref().map(|h| h.workflow_engine()) else {
            apply_workflow_engine_availability(&mut self.state.workflows, false);
            self.state.workflows.run_launcher.error =
                Some(workflow_offline_banner_text().to_string());
            cx.notify();
            return;
        };

        self.state.workflows.run_launcher.submitting = true;
        self.state.workflows.run_launcher.error = None;
        self.state.workflows.action_pending = true;
        // Protect custom-step draft uploads until `start_run` binds them.
        let in_flight_upload_ids: Vec<String> = self
            .state
            .workflows
            .run_launcher
            .custom_steps
            .iter()
            .flat_map(|step| step.attachments.iter())
            .filter(|att| att.kind == ATTACHMENT_KIND_UPLOAD && !att.id.is_empty())
            .map(|att| att.id.clone())
            .collect();
        self.state
            .workflows
            .in_flight_upload_ids
            .extend(in_flight_upload_ids.iter().cloned());
        self.sync_protected_attachment_ids();
        self.workflow_refresh_generation = self.workflow_refresh_generation.saturating_add(1);
        cx.notify();

        let now_ms = now_epoch_ms();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { execute_start_run_blocking(&engine, input, now_ms) })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                view.state.workflows.run_launcher.submitting = false;
                view.state.workflows.action_pending = false;
                for id in &in_flight_upload_ids {
                    view.state.workflows.in_flight_upload_ids.remove(id);
                }
                match result {
                    Ok((run_id, templates, runs)) => {
                        view.workflow_refresh_generation =
                            view.workflow_refresh_generation.saturating_add(1);
                        view.apply_replaced_workflows(templates, runs, cx);
                        // Submitted step drafts are Bound to the new run.
                        view.state
                            .workflows
                            .step_attachment_ui
                            .created_draft_upload_ids
                            .retain(|id| !in_flight_upload_ids.contains(id));
                        if should_close_workflow_modal_on_submit(&view.state.active_modal, false) {
                            view.state.open_workflows(WorkflowTab::Runs, Some(run_id));
                            view.sync_workflow_checkpoint_note_input(cx);
                            view.sync_composer_state(cx);
                            view.close_active_modal(window, cx);
                        } else {
                            view.state.workflows.select_run(Some(run_id));
                            view.sync_workflow_checkpoint_note_input(cx);
                            view.sync_composer_state(cx);
                        }
                    }
                    Err(err) => {
                        view.state.workflows.run_launcher.error = Some(format_workflow_error(&err));
                        if should_refresh_workflows_on_error(&err) {
                            view.refresh_workflows_from_engine(cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_wf_delete_template(&mut self, template_id: String, cx: &mut Context<Self>) {
        self.run_workflow_engine_action(
            move |engine, now_ms| engine.delete_template(&template_id, now_ms),
            |view, _cx| {
                view.state.workflows.pending_delete_template_id = None;
            },
            |view, msg, _cx| {
                view.state.workflows.action_error = Some(msg);
            },
            cx,
        );
    }

    pub(crate) fn handle_wf_pause_run(&mut self, run_id: String, cx: &mut Context<Self>) {
        self.run_workflow_engine_action(
            move |engine, now_ms| engine.pause_run(&run_id, now_ms).map(|_| ()),
            |_, _| {},
            |view, msg, _cx| {
                view.state.workflows.action_error = Some(msg);
            },
            cx,
        );
    }

    pub(crate) fn handle_wf_resume_run(
        &mut self,
        run_id: String,
        action: ResumeRunAction,
        retry_mode: WorkflowRetrySessionMode,
        cx: &mut Context<Self>,
    ) {
        self.run_workflow_engine_action(
            move |engine, now_ms| {
                engine
                    .resume_run(
                        &run_id,
                        ResumeRunInput {
                            action,
                            retry_session_mode: Some(retry_mode),
                            note: String::new(),
                        },
                        now_ms,
                    )
                    .map(|_| ())
            },
            |_, _| {},
            |view, msg, _cx| {
                view.state.workflows.action_error = Some(msg);
            },
            cx,
        );
    }

    fn handle_wf_decide_checkpoint(
        &mut self,
        run_id: String,
        action: CheckpointDecisionAction,
        target_step_index: Option<usize>,
        retry_mode: WorkflowRetrySessionMode,
        cx: &mut Context<Self>,
    ) {
        let note = self.wf_checkpoint_note_input.read(cx).content().to_string();
        let feature_manager = self
            .server_handle
            .as_ref()
            .and_then(|h| h.feature_manager());
        self.run_workflow_engine_action(
            move |engine, now_ms| {
                let input = CheckpointDecisionInput {
                    action,
                    target_step_index,
                    retry_session_mode: (action == CheckpointDecisionAction::Retry)
                        .then_some(retry_mode),
                    note,
                };
                if let Some(fm) = feature_manager {
                    fm.decide_checkpoint(&run_id, input, now_ms).map(|_| ())
                } else {
                    engine.decide_checkpoint(&run_id, input, now_ms).map(|_| ())
                }
            },
            |view, cx| {
                view.synced_wf_checkpoint_key = None;
                view.wf_checkpoint_note_input
                    .update(cx, |input, cx| input.restore_text(String::new(), cx));
                view.state.workflows.checkpoint_retry_target_index = None;
            },
            |view, msg, _cx| {
                view.state.workflows.action_error = Some(msg);
            },
            cx,
        );
    }

    fn handle_wf_cancel_run(
        &mut self,
        run_id: String,
        stop_active_session: bool,
        cx: &mut Context<Self>,
    ) {
        self.run_workflow_engine_action(
            move |engine, now_ms| {
                engine
                    .cancel_run(
                        &run_id,
                        CancelRunInput {
                            stop_active_session,
                        },
                        now_ms,
                    )
                    .map(|_| ())
            },
            |view, _cx| {
                view.state.workflows.cancel_stop_active_session = false;
            },
            |view, msg, _cx| {
                view.state.workflows.action_error = Some(msg);
            },
            cx,
        );
    }

    fn handle_wf_toggle_auto_approve(
        &mut self,
        run_id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        self.run_workflow_engine_action(
            move |engine, now_ms| {
                engine
                    .set_run_auto_approve(&run_id, enabled, now_ms)
                    .map(|_| ())
            },
            |_, _| {},
            |view, msg, _cx| {
                view.state.workflows.action_error = Some(msg);
            },
            cx,
        );
    }

    fn handle_wf_delete_run(&mut self, run_id: String, cx: &mut Context<Self>) {
        self.run_workflow_engine_action(
            move |engine, now_ms| engine.delete_run(&run_id, now_ms),
            |view, _cx| {
                view.state.workflows.pending_delete_run_id = None;
            },
            |view, msg, _cx| {
                view.state.workflows.action_error = Some(msg);
            },
            cx,
        );
    }

    /// Renders a dismissible workflow action error banner shared between Chat and Workflows views.
    pub(crate) fn render_workflow_action_error_banner(
        &self,
        dismiss_id: &'static str,
        message: String,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        div()
            .w_full()
            .min_w(px(0.0))
            .flex_shrink_0()
            .px(px(16.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(p.status_negative_border)
            .bg(p.status_negative_surface)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(message),
            )
            .child(
                div()
                    .id(dismiss_id)
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .hover(|style| style.bg(p.status_negative_surface))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.workflows.action_error = None;
                        cx.notify();
                    }))
                    .child("✕"),
            )
    }

    /// Renders the full-width Workflows screen when [`ChatViewMode::Workflows`] is active,
    /// using the same sidebar + master list + detail layout as Conversations and Features.
    pub(crate) fn render_workflows_view(&self, now_ms: i64, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ui = &self.state.workflows;
        let offline = ui.offline_unavailable;

        let mut content = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .bg(p.bg_session_detail)
            .flex()
            .flex_col()
            .overflow_hidden();

        if offline {
            content = content.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(16.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.accent_amber_ink)
                    .child(icon(IconName::AlertTriangle, p.accent_amber_ink, px(14.0)))
                    .child(workflow_offline_banner_text()),
            );
        }

        if let Some(err) = ui.action_error.as_deref() {
            content = content.child(self.render_workflow_action_error_banner(
                "wf-dismiss-action-err",
                err.to_string(),
                cx,
            ));
        }

        let body: AnyElement = match ui.tab {
            WorkflowTab::Runs => self.render_workflow_runs_tab(now_ms, cx).into_any_element(),
            WorkflowTab::Templates => self.render_workflow_templates_view(cx).into_any_element(),
            WorkflowTab::Schedules => self.render_workflow_schedules_view(cx).into_any_element(),
        };

        let mut row = div()
            .size_full()
            .flex()
            .flex_row()
            .bg(p.bg_session_detail)
            .overflow_hidden();

        if !ui.sidebar_collapsed {
            row = row.child(self.render_workflow_sidebar_pane(p, cx)).child(
                crate::ui_kit::column_resize_handle(
                    "column-resize-sidebar",
                    self.column_drag.is_some_and(|drag| {
                        drag.column == crate::shell_layout::ResizeColumn::Sidebar
                    }),
                    p,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                        this.on_column_resize_down(
                            crate::shell_layout::ResizeColumn::Sidebar,
                            event,
                            cx,
                        );
                    }),
                ),
            );
        }

        row.child(content.child(div().flex_1().min_h(px(0.0)).w_full().flex().child(body)))
    }

    fn render_workflow_sidebar_pane(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ui = &self.state.workflows;
        let active_count = self.state.active_workflow_runs_count();
        let total_runs = ui.runs.len();
        let template_count = ui.templates.len();
        let automation_enabled_count = self.state.automations.enabled_count();
        let actions_disabled = ui.offline_unavailable || ui.action_pending;

        let mut col = div()
            .id("wf-sidebar-scroll")
            .w(px(self.state.shell_layout.sidebar_width))
            .flex_shrink_0()
            .h_full()
            .bg(p.bg_deep)
            .overflow_y_scroll()
            .overflow_x_hidden()
            .px(px(10.0))
            .pt(px(8.0))
            .pb(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0));

        if self.state.selected_session_id.is_some() {
            col = col.child(
                ui_kit::sidebar_row(
                    "wf-back-to-chat-btn",
                    Some(ui_kit::SidebarRowLeading::Icon {
                        name: IconName::ArrowLeft,
                        accent: None,
                    }),
                    "Back to chat",
                    None,
                    false,
                    None,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
                })),
            );
        }

        let runs_active = ui.tab == WorkflowTab::Runs;
        let runs_trailing = (active_count > 0).then(|| {
            let dot_color = if ui.offline_unavailable {
                p.text_muted
            } else {
                p.status_positive
            };
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(ui_kit::status_dot(dot_color, px(6.0)))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(if runs_active {
                            p.text_primary
                        } else {
                            p.text_muted
                        })
                        .child(total_runs.to_string()),
                )
                .into_any_element()
        });

        col = col
            .child(
                ui_kit::sidebar_row(
                    "wf-tab-runs",
                    Some(ui_kit::SidebarRowLeading::Icon {
                        name: IconName::Activity,
                        accent: None,
                    }),
                    "Runs",
                    (active_count == 0).then_some(total_runs),
                    runs_active,
                    runs_trailing,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.workflows.set_tab(WorkflowTab::Runs);
                    this.sync_workflow_checkpoint_note_input(cx);
                    cx.notify();
                })),
            )
            .child(
                ui_kit::sidebar_row(
                    "wf-tab-templates",
                    Some(ui_kit::SidebarRowLeading::Icon {
                        name: IconName::Layers,
                        accent: None,
                    }),
                    "Templates",
                    Some(template_count),
                    ui.tab == WorkflowTab::Templates,
                    None,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.workflows.set_tab(WorkflowTab::Templates);
                    this.sync_workflow_checkpoint_note_input(cx);
                    cx.notify();
                })),
            )
            .child(
                ui_kit::sidebar_row(
                    "wf-tab-schedules",
                    Some(ui_kit::SidebarRowLeading::Icon {
                        name: IconName::Clock,
                        accent: None,
                    }),
                    "Schedules",
                    Some(automation_enabled_count),
                    ui.tab == WorkflowTab::Schedules,
                    None,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.workflows.set_tab(WorkflowTab::Schedules);
                    this.sync_workflow_checkpoint_note_input(cx);
                    cx.notify();
                })),
            );

        if ui.tab == WorkflowTab::Runs {
            let active_only = ui.filter == WorkflowRunFilter::Active;
            let active_trailing = (active_count > 0).then(|| {
                let dot_color = if ui.offline_unavailable {
                    p.text_muted
                } else {
                    p.status_positive
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(ui_kit::status_dot(dot_color, px(6.0)))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(if active_only {
                                p.text_primary
                            } else {
                                p.text_muted
                            })
                            .child(active_count.to_string()),
                    )
                    .into_any_element()
            });

            col = col
                .child(div().mt(px(8.0)).child(ui_kit::section_header(
                    "wf-sidebar-section-filter",
                    "Filter",
                    false,
                    None,
                    None,
                    p,
                )))
                .child(
                    ui_kit::sidebar_row(
                        "wf-filter-active",
                        Some(ui_kit::SidebarRowLeading::Icon {
                            name: IconName::Activity,
                            accent: None,
                        }),
                        "Đang chạy",
                        (active_count == 0).then_some(0),
                        active_only,
                        active_trailing,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.workflows.set_filter(WorkflowRunFilter::Active);
                        this.sync_workflow_checkpoint_note_input(cx);
                        cx.notify();
                    })),
                )
                .child(
                    ui_kit::sidebar_row(
                        "wf-filter-all",
                        Some(ui_kit::SidebarRowLeading::Icon {
                            name: IconName::CheckCircle,
                            accent: None,
                        }),
                        "Tất cả",
                        Some(total_runs),
                        !active_only,
                        None,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.workflows.set_filter(WorkflowRunFilter::All);
                        this.sync_workflow_checkpoint_note_input(cx);
                        cx.notify();
                    })),
                );
        }

        let start_run_row = ui_kit::sidebar_row(
            "wf-start-run-btn",
            Some(ui_kit::SidebarRowLeading::Icon {
                name: IconName::Plus,
                accent: Some(p.accent_primary),
            }),
            "Chạy Workflow",
            None,
            false,
            None,
            p,
        )
        .when(actions_disabled, |el| el.opacity(0.45))
        .when(!actions_disabled, |el| {
            el.on_click(cx.listener(|this, _event, window, cx| {
                let preselect_tpl = (this.state.workflows.tab == WorkflowTab::Templates)
                    .then(|| {
                        this.state
                            .workflows
                            .selected_template()
                            .map(|tpl| tpl.id.clone())
                    })
                    .flatten();
                this.open_workflow_run_modal(preselect_tpl, None, window, cx);
            }))
        });

        let new_tpl_row = ui_kit::sidebar_row(
            "wf-new-template-btn",
            Some(ui_kit::SidebarRowLeading::Icon {
                name: IconName::Layers,
                accent: None,
            }),
            "Tạo Template",
            None,
            false,
            None,
            p,
        )
        .when(actions_disabled, |el| el.opacity(0.45))
        .when(!actions_disabled, |el| {
            el.on_click(cx.listener(|this, _event, window, cx| {
                this.open_workflow_template_modal(None, window, cx);
            }))
        });

        col = col
            .child(div().mt(px(8.0)).child(ui_kit::section_header(
                "wf-sidebar-section-actions",
                "Actions",
                false,
                None,
                None,
                p,
            )))
            .child(start_run_row)
            .child(new_tpl_row);

        col
    }

    fn render_workflow_runs_tab(&self, now_ms: i64, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let mode = self.state.theme.mode;
        let ui = &self.state.workflows;
        let active_only = ui.filter == WorkflowRunFilter::Active;
        let filtered_runs = self.state.filtered_workflow_runs();
        let disabled = ui.offline_unavailable || ui.action_pending;

        let (header_title, header_icon) = if active_only {
            ("Đang chạy", IconName::Activity)
        } else {
            ("Tất cả", IconName::CheckCircle)
        };

        let new_run_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "wf-list-new-run-btn",
                IconName::Plus,
                px(28.0),
                px(16.0),
                false,
                p,
            ),
            if ui.offline_unavailable {
                "Chạy Workflow (offline)"
            } else {
                "Chạy Workflow"
            },
            p,
        )
        .when(!disabled, |btn| {
            btn.on_click(cx.listener(|this, _event, window, cx| {
                this.open_workflow_run_modal(None, None, window, cx);
            }))
        });

        let list_header = div()
            .h(px(50.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(header_icon, p.text_muted, px(14.0)).flex_shrink_0())
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(header_title),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child(format!("{}", filtered_runs.len())),
                    ),
            )
            .child(new_run_btn);

        let mut runs_list = div()
            .id("wf-runs-scroll")
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.wf_runs_scroll)
            .flex()
            .flex_col();

        if filtered_runs.is_empty() {
            let msg = if active_only {
                "Không có workflow nào đang chạy."
            } else {
                "Chưa có workflow run nào."
            };
            runs_list = runs_list.p(px(10.0)).child(empty_state_card(msg));
        } else {
            for (idx, run) in filtered_runs.iter().enumerate() {
                let is_selected = ui.selected_run_id.as_deref() == Some(run.id.as_str());
                let status_label = workflow_run_status_label(run.status);
                let tone = workflow_run_tone(run.status);
                let (card_bg, accent_bar_color, hover_bg) =
                    wf_run_card_palette(run.status, is_selected, mode, p);
                let run_id = run.id.clone();
                let step_progress = workflow_run_step_progress_label(run);
                let run_title = if run.name.trim().is_empty() {
                    run.id.clone()
                } else {
                    run.name.clone()
                };
                let rel_time = format_relative_time(run.updated_at_ms, now_ms);
                let emphasize_title = is_selected || run.status.is_active();

                let mut top_row = div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(13.0))
                            .line_height(px(18.0))
                            .font_weight(if emphasize_title {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(p.text_primary)
                            .child(run_title),
                    );
                if !rel_time.is_empty() {
                    top_row = top_row.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .line_height(px(16.0))
                            .text_color(if is_selected {
                                p.text_secondary
                            } else {
                                p.text_muted
                            })
                            .child(rel_time),
                    );
                }

                let mut meta_left = div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(5.0));
                if !run.project_name.trim().is_empty() {
                    meta_left = meta_left.child(
                        div()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child(run.project_name.clone()),
                    );
                    meta_left = meta_left.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child("·"),
                    );
                }
                meta_left = meta_left.child(
                    div()
                        .flex_shrink_0()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(p.text_muted)
                        .child(step_progress),
                );

                let bottom_row = div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(meta_left)
                    .child(wf_compact_pill(status_label, tone, p));

                let mut row = div()
                    .id(("wf-run-row", idx))
                    .relative()
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .bg(card_bg)
                    .hover(move |style| style.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.workflows.select_run(Some(run_id.clone()));
                        this.sync_workflow_checkpoint_note_input(cx);
                        cx.notify();
                    }))
                    .child(top_row)
                    .child(bottom_row);

                if let Some(bar_color) = accent_bar_color {
                    row = row.child(
                        div()
                            .absolute()
                            .left(px(0.0))
                            .top(px(0.0))
                            .bottom(px(0.0))
                            .w(px(3.0))
                            .bg(bar_color),
                    );
                }

                runs_list = runs_list.child(row);
            }
        }

        let left_pane = div()
            .w(px(self.state.shell_layout.inbox_width))
            .h_full()
            .flex_shrink_0()
            .bg(p.bg_session_list)
            .flex()
            .flex_col()
            .child(list_header)
            .child(runs_list);

        let right_pane = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(match ui.selected_run() {
                Some(run) => self.render_workflow_run_detail(run, cx),
                None => div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .p(px(24.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .max_w(px(360.0))
                            .p(px(20.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_card)
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .items_center()
                            .child(icon(IconName::Activity, p.text_muted, px(22.0)))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("Chọn hoặc chạy Workflow"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(p.text_muted)
                                    .child("Chọn một workflow run bên trái hoặc bấm \"Chạy Workflow\" ở sidebar."),
                            ),
                    ),
            });

        div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_row()
            .child(left_pane)
            .child(
                crate::ui_kit::column_resize_handle(
                    "column-resize-inbox",
                    self.column_drag.is_some_and(|drag| {
                        drag.column == crate::shell_layout::ResizeColumn::Inbox
                    }),
                    p,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                        this.on_column_resize_down(
                            crate::shell_layout::ResizeColumn::Inbox,
                            event,
                            cx,
                        );
                    }),
                ),
            )
            .child(right_pane)
    }

    fn render_workflow_templates_view(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ui = &self.state.workflows;
        let disabled = ui.offline_unavailable || ui.action_pending;

        let new_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "wf-tpl-header-new-btn",
                IconName::Plus,
                px(28.0),
                px(16.0),
                false,
                p,
            ),
            "Tạo Template",
            p,
        )
        .when(!disabled, |btn| {
            btn.on_click(cx.listener(|this, _event, window, cx| {
                this.open_workflow_template_modal(None, window, cx);
            }))
        });

        let header = div()
            .h(px(50.0))
            .px(px(16.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon(IconName::Layers, p.text_muted, px(15.0)))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Templates"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child(format!("{}", ui.templates.len())),
                    ),
            )
            .child(new_btn);

        div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(self.render_workflow_templates_tab(cx))
    }

    fn render_workflow_schedules_view(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let enabled_count = self.state.automations.enabled_count();

        let header = div()
            .h(px(50.0))
            .px(px(16.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(icon(IconName::Clock, p.text_muted, px(15.0)))
            .child(
                div()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child("Schedules"),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child(format!("{enabled_count} đang bật")),
            );

        div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(self.render_automation_schedules_tab(cx))
    }

    fn render_workflow_run_detail(&self, run: &WorkflowRun, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ui = &self.state.workflows;
        let disabled = ui.offline_unavailable || ui.action_pending;
        let status_label = workflow_run_status_label(run.status);
        let tone = workflow_run_tone(run.status);
        let run_title = if run.name.trim().is_empty() {
            run.id.clone()
        } else {
            run.name.clone()
        };

        let target_session_id = [
            run.current_session_id.trim(),
            run.attached_session_id.trim(),
            run.parent_session_id.trim(),
        ]
        .into_iter()
        .find(|sid| !sid.is_empty() && self.session_exists_in_state(sid))
        .map(str::to_string);

        let mut subtitle_parts = Vec::new();
        if !run.project_name.trim().is_empty() {
            subtitle_parts.push(run.project_name.clone());
        }
        subtitle_parts.push(workflow_run_step_progress_label(run));
        if !run.template_name.trim().is_empty() {
            subtitle_parts.push(run.template_name.clone());
        }

        let detail_actions = (run.status != WorkflowRunStatus::Running)
            .then(|| WorkflowRunDetailActions::for_run(run))
            .flatten();

        // Compact 50px header: only primary state action + Open Session + `⋯` menu.
        let mut header_actions = div().flex().items_center().gap(px(6.0)).flex_shrink_0();

        if let Some(sid) = target_session_id {
            header_actions = header_actions.child(
                wf_compact_button("wf-detail-open-session", "Mở phiên", false, false, false, p)
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.state.workflows.detail_menu_open = false;
                        this.handle_open_workflow_session(&sid, window, cx);
                    })),
            );
        }

        if run.status == WorkflowRunStatus::Running {
            let pause_id = run.id.clone();
            header_actions =
                header_actions.child(
                    wf_compact_button("wf-detail-pause", "Tạm dừng", false, false, disabled, p)
                        .when(!disabled, |btn| {
                            btn.bg(p.accent_amber_surface)
                                .border_color(p.accent_amber_border)
                                .text_color(p.accent_amber_ink)
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.state.workflows.detail_menu_open = false;
                                    this.handle_wf_pause_run(pause_id.clone(), cx);
                                }))
                        }),
                );
        } else if let Some(actions) = detail_actions
            && actions.can_direct_resume
            && !actions.can_retry_modes
        {
            let rid = run.id.clone();
            header_actions =
                header_actions.child(
                    wf_compact_button("wf-detail-resume", "Tiếp tục", true, false, disabled, p)
                        .when(!disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                this.state.workflows.detail_menu_open = false;
                                this.handle_wf_resume_run(
                                    rid.clone(),
                                    ResumeRunAction::Retry,
                                    WorkflowRetrySessionMode::Reuse,
                                    cx,
                                );
                            }))
                        }),
                );
        }

        let menu_open = ui.detail_menu_open;
        let menu_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "wf-detail-menu-btn",
                IconName::MoreHorizontal,
                px(28.0),
                px(16.0),
                menu_open,
                p,
            ),
            "Thao tác khác",
            p,
        )
        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
            cx.stop_propagation();
        })
        .on_click(cx.listener(|this, _event, _window, cx| {
            cx.stop_propagation();
            this.state.workflows.detail_menu_open = !this.state.workflows.detail_menu_open;
            if !this.state.workflows.detail_menu_open {
                this.state.workflows.pending_delete_run_id = None;
            }
            cx.notify();
        }));
        header_actions = header_actions.child(menu_btn);

        let header = div()
            .min_h(px(50.0))
            .px(px(16.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child(run_title),
                            )
                            .child(wf_status_pill(status_label, tone, p)),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child(subtitle_parts.join(" · ")),
                    ),
            )
            .child(header_actions);

        // Build `⋯` popover menu for secondary / config / destructive actions.
        let popover_menu = menu_open.then(|| {
            let mut menu = div()
                .id("wf-detail-menu-popover")
                .occlude()
                .absolute()
                .top(px(46.0))
                .right(px(16.0))
                .w(px(220.0))
                .p(px(6.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.border_strong)
                .bg(ui_kit::popover_menu_bg(p))
                .shadow_md()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                });

            if run.status.is_active() {
                let aa_run_id = run.id.clone();
                let next_aa = !run.auto_approve;
                let aa_label = if run.auto_approve {
                    "Tự duyệt: Bật"
                } else {
                    "Tự duyệt: Tắt"
                };
                menu = menu.child(
                    div()
                        .id("wf-detail-auto-approve")
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .text_size(px(12.0))
                        .text_color(if run.auto_approve {
                            p.status_positive_ink
                        } else {
                            p.text_primary
                        })
                        .when(!disabled, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(p.bg_hover))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.state.workflows.detail_menu_open = false;
                                    this.handle_wf_toggle_auto_approve(
                                        aa_run_id.clone(),
                                        next_aa,
                                        cx,
                                    );
                                }))
                        })
                        .when(disabled, |el| el.opacity(0.45))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(icon(
                                    IconName::ShieldCheck,
                                    if run.auto_approve {
                                        p.status_positive_ink
                                    } else {
                                        p.text_muted
                                    },
                                    px(14.0),
                                ))
                                .child(aa_label),
                        ),
                );
            }

            if WorkflowRunStepsEditorDraft::from_run(run).is_some() {
                let is_editing = ui.run_editor.as_ref().is_some_and(|ed| ed.run_id == run.id);
                let edit_run = run.clone();
                menu = menu.child(
                    div()
                        .id("wf-detail-edit-steps")
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(12.0))
                        .text_color(if is_editing {
                            p.accent_primary
                        } else {
                            p.text_primary
                        })
                        .when(!disabled, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(p.bg_hover))
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    this.state.workflows.detail_menu_open = false;
                                    this.handle_wf_run_editor_open(&edit_run, window, cx);
                                }))
                        })
                        .when(disabled, |el| el.opacity(0.45))
                        .child(icon(IconName::Pencil, p.text_muted, px(14.0)))
                        .child("Sửa bước"),
                );
            }

            menu = menu.child(div().my(px(4.0)).h(px(1.0)).w_full().bg(p.border_hairline));

            if run.status.is_active() {
                if !run.current_session_id.trim().is_empty() {
                    let stop_on = ui.cancel_stop_active_session;
                    menu = menu.child(
                        div()
                            .id("wf-detail-cancel-stop-toggle")
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(p.bg_hover))
                            .text_size(px(11.5))
                            .text_color(if stop_on {
                                p.status_negative_ink
                            } else {
                                p.text_secondary
                            })
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.workflows.cancel_stop_active_session =
                                    !this.state.workflows.cancel_stop_active_session;
                                cx.notify();
                            }))
                            .child(if stop_on { "☑" } else { "☐" })
                            .child("Dừng phiên đang chạy"),
                    );
                }
                let cancel_id = run.id.clone();
                let stop_session = ui.cancel_stop_active_session;
                menu = menu.child(
                    div()
                        .id("wf-detail-cancel")
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.status_negative_ink)
                        .when(!disabled, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(p.status_negative_surface))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.state.workflows.detail_menu_open = false;
                                    this.handle_wf_cancel_run(cancel_id.clone(), stop_session, cx);
                                }))
                        })
                        .when(disabled, |el| el.opacity(0.45))
                        .child(icon(IconName::Square, p.status_negative_ink, px(13.0)))
                        .child("Hủy Workflow"),
                );
            } else {
                let pending_del = ui.pending_delete_run_id.as_deref() == Some(run.id.as_str());
                if pending_del {
                    let del_id = run.id.clone();
                    menu = menu
                        .child(
                            div()
                                .id("wf-detail-delete-confirm")
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(6.0))
                                .bg(p.status_negative_surface)
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.status_negative_ink)
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.state.workflows.detail_menu_open = false;
                                    this.handle_wf_delete_run(del_id.clone(), cx);
                                }))
                                .child("Xác nhận xóa"),
                        )
                        .child(
                            div()
                                .id("wf-detail-delete-cancel")
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(p.bg_hover))
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .text_color(p.text_secondary)
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.state.workflows.pending_delete_run_id = None;
                                    cx.notify();
                                }))
                                .child("Hủy"),
                        );
                } else {
                    let req_del = run.id.clone();
                    menu = menu.child(
                        div()
                            .id("wf-detail-delete")
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(12.0))
                            .text_color(p.status_negative_ink)
                            .when(!disabled, |el| {
                                el.cursor_pointer()
                                    .hover(|s| s.bg(p.status_negative_surface))
                                    .on_click(cx.listener(move |this, _event, _window, cx| {
                                        this.state.workflows.pending_delete_run_id =
                                            Some(req_del.clone());
                                        cx.notify();
                                    }))
                            })
                            .when(disabled, |el| el.opacity(0.45))
                            .child(icon(IconName::Trash, p.status_negative_ink, px(13.0)))
                            .child("Xóa Workflow"),
                    );
                }
            }

            menu
        });

        let mut scroll_body = div()
            .id("wf-run-detail-scroll")
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.wf_run_detail_scroll)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(14.0));

        // Contextual recovery actions right inside the status banner.
        let mut recovery_btns = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .flex_shrink_0();
        let mut has_recovery = false;
        if let Some(actions) = detail_actions {
            if actions.can_retry_modes {
                let rid_reuse = run.id.clone();
                let rid_new = run.id.clone();
                has_recovery = true;
                recovery_btns = recovery_btns
                    .child(
                        wf_compact_button(
                            "wf-detail-retry-reuse",
                            "Dùng lại phiên",
                            true,
                            false,
                            disabled,
                            p,
                        )
                        .when(!disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                this.handle_wf_resume_run(
                                    rid_reuse.clone(),
                                    ResumeRunAction::Retry,
                                    WorkflowRetrySessionMode::Reuse,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .child(
                        wf_compact_button(
                            "wf-detail-retry-new",
                            "Phiên mới",
                            false,
                            false,
                            disabled,
                            p,
                        )
                        .when(!disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                this.handle_wf_resume_run(
                                    rid_new.clone(),
                                    ResumeRunAction::Retry,
                                    WorkflowRetrySessionMode::New,
                                    cx,
                                );
                            }))
                        }),
                    );
            }
            if actions.can_skip {
                let rid_skip = run.id.clone();
                has_recovery = true;
                recovery_btns =
                    recovery_btns.child(
                        wf_compact_button("wf-detail-skip", "Bỏ qua", false, false, disabled, p)
                            .when(!disabled, |btn| {
                                btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.handle_wf_resume_run(
                                        rid_skip.clone(),
                                        ResumeRunAction::Skip,
                                        WorkflowRetrySessionMode::Reuse,
                                        cx,
                                    );
                                }))
                            }),
                    );
            }
        }

        if run.waiting_current_turn {
            scroll_body = scroll_body.child(
                div()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(Rgba {
                        a: 0.35,
                        ..p.accent_primary
                    })
                    .bg(Rgba {
                        a: 0.08,
                        ..p.accent_primary
                    })
                    .text_size(px(12.0))
                    .text_color(p.text_primary)
                    .child(
                        "Đang chờ lượt hiện tại của phiên gắn kèm kết thúc trước khi chạy Bước 1.",
                    ),
            );
        }

        let pause_text = run.pause_reason.trim();
        let err_text = run.error_message.trim();
        let banner_reason = if !pause_text.is_empty() {
            Some((pause_text, true))
        } else if !err_text.is_empty() {
            Some((err_text, false))
        } else {
            None
        };

        if let Some((reason, is_amber)) = banner_reason {
            let (bg, border, ink) = if is_amber {
                (
                    p.accent_amber_surface,
                    p.accent_amber_border,
                    p.accent_amber_ink,
                )
            } else {
                (
                    p.status_negative_surface,
                    p.status_negative_border,
                    p.status_negative_ink,
                )
            };
            let mut banner = div()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(border)
                .bg(bg)
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(180.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(IconName::AlertTriangle, ink, px(14.0)).flex_shrink_0())
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(ink)
                                .child(reason.to_string()),
                        ),
                );
            if has_recovery {
                banner = banner.child(recovery_btns);
            }
            scroll_body = scroll_body.child(banner);
        } else if has_recovery {
            scroll_body = scroll_body.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.text_secondary)
                            .child("Chọn cách tiếp tục bước hiện tại:"),
                    )
                    .child(recovery_btns),
            );
        }

        if self.state.active_modal == ActiveModal::None
            && ui.run_editor.as_ref().is_some_and(|ed| ed.run_id == run.id)
        {
            scroll_body = scroll_body.child(self.render_workflow_run_editor_section(run, cx));
        }

        if run.status == WorkflowRunStatus::WaitingCheckpoint {
            scroll_body = scroll_body.child(self.render_workflow_checkpoint_card(run, false, cx));
        }

        // Vertical Timeline for steps.
        let total_steps = run.steps.len();
        let mut timeline = div().w_full().flex().flex_col().gap(px(4.0)).child(
            div()
                .pb(px(6.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_muted)
                .child(format!("CÁC BƯỚC ({total_steps})")),
        );

        let shown_banner_reason = banner_reason.map(|(r, _)| r);

        for (idx, step) in run.steps.iter().enumerate() {
            let is_last = idx + 1 == total_steps;
            let is_current = run.status.is_active()
                && !run.waiting_current_turn
                && isize::try_from(idx).ok() == Some(run.current_step_index);
            let st_label = workflow_step_status_label(step.status);
            let st_tone = workflow_step_tone(step.status);
            let (_, _, st_ink) = wf_tone_colors(st_tone, p);
            let toggle_key = workflow_step_toggle_key(&run.id, &step.spec.id, idx);
            let show_rendered = ui.expanded_rendered_steps.contains(&toggle_key);
            let show_output = ui.expanded_output_steps.contains(&toggle_key);

            let kind_tag = match step.spec.kind {
                WorkflowStepKind::AgentPrompt => workflow_session_mode_label(
                    step.spec
                        .session_mode
                        .unwrap_or(WorkflowSessionMode::Continue),
                )
                .to_string(),
                WorkflowStepKind::Checkpoint => "Checkpoint".to_string(),
                WorkflowStepKind::EvaluateResult => "Evaluate".to_string(),
                WorkflowStepKind::RunScript => "Script".to_string(),
                WorkflowStepKind::UpdateTaskStatus => {
                    if step.spec.target_status.trim().is_empty() {
                        "Cập nhật Task".to_string()
                    } else {
                        format!("Task → {}", step.spec.target_status)
                    }
                }
            };

            let mut meta_parts = vec![kind_tag];
            if step.attempts > 1 {
                meta_parts.push(format!("Lần {}", step.attempts));
            }
            if !step.spec.model.trim().is_empty() {
                meta_parts.push(step.spec.model.clone());
            }

            let node_element: AnyElement = match step.status {
                WorkflowStepStatus::Completed => div()
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_full()
                    .bg(p.status_positive_surface)
                    .border_1()
                    .border_color(p.status_positive_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(icon(IconName::Check, p.status_positive_ink, px(12.0)))
                    .into_any_element(),
                WorkflowStepStatus::Running => div()
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_full()
                    .bg(p.status_positive_surface)
                    .border_1()
                    .border_color(p.status_positive_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(ui_kit::status_spinner(
                        ("wf-step-spin", idx),
                        ui_kit::StatusSpinnerTone::Running,
                        px(12.0),
                        p,
                    ))
                    .into_any_element(),
                WorkflowStepStatus::Failed => div()
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_full()
                    .bg(p.status_negative_surface)
                    .border_1()
                    .border_color(p.status_negative_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(icon(IconName::X, p.status_negative_ink, px(12.0)))
                    .into_any_element(),
                WorkflowStepStatus::Waiting => div()
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_full()
                    .bg(p.accent_amber_surface)
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent_amber_ink)
                    .child(format!("{}", idx + 1))
                    .into_any_element(),
                WorkflowStepStatus::Pending | WorkflowStepStatus::Skipped => div()
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_full()
                    .bg(p.bg_raised)
                    .border_1()
                    .border_color(if is_current {
                        p.accent_primary
                    } else {
                        p.border_strong
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if is_current {
                        p.accent_primary
                    } else {
                        p.text_muted
                    })
                    .child(format!("{}", idx + 1))
                    .into_any_element(),
            };

            let gutter = div()
                .w(px(24.0))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .items_center()
                .child(node_element)
                .when(!is_last, |el| {
                    el.child(
                        div()
                            .flex_1()
                            .min_h(px(14.0))
                            .w(px(1.5))
                            .my(px(4.0))
                            .bg(p.border_hairline),
                    )
                });

            let mut step_body = div()
                .flex_1()
                .min_w(px(0.0))
                .pb(if is_last { px(4.0) } else { px(16.0) })
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(13.0))
                                .font_weight(
                                    if is_current || step.status == WorkflowStepStatus::Failed {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    },
                                )
                                .text_color(
                                    if step.status == WorkflowStepStatus::Pending && !is_current {
                                        p.text_secondary
                                    } else {
                                        p.text_primary
                                    },
                                )
                                .child(step_display_title(&step.spec, idx)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(st_ink)
                                .child(st_label),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(p.text_muted)
                        .child(meta_parts.join(" · ")),
                );

            if !step.note.trim().is_empty() {
                step_body = step_body.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.accent_primary)
                        .child(format!("Ghi chú: {}", step.note)),
                );
            }

            let step_err = step.error_message.trim();
            if !step_err.is_empty()
                && shown_banner_reason != Some(step_err)
                && !shown_banner_reason.is_some_and(|r| r.contains(step_err))
            {
                step_body = step_body.child(metadata_error_banner(step_err, p));
            }

            if !step.spec.attachments.is_empty() {
                let step_ws =
                    find_session_workspace_path(&self.state, &step.session_id).or_else(|| {
                        let ws = run.workspace_path.trim();
                        (!ws.is_empty()).then(|| ws.to_string())
                    });
                let view_entity = cx.entity();
                step_body = step_body.child(self.render_message_attachments(
                    &step.spec.attachments,
                    step_ws.as_deref(),
                    &view_entity,
                ));
            }

            let step_sid = step.session_id.trim().to_string();
            let has_step_sess = !step_sid.is_empty() && self.session_exists_in_state(&step_sid);
            let has_rendered = !step.rendered_prompt.trim().is_empty();
            let has_output = !step.output_summary.trim().is_empty();

            if has_step_sess || has_rendered || has_output {
                let mut links = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(12.0))
                    .pt(px(2.0));

                if has_step_sess {
                    links = links.child(
                        div()
                            .id(("wf-step-open-sess", idx))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(p.accent_primary)
                            .hover(|s| s.text_color(p.text_primary))
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.handle_open_workflow_session(&step_sid, window, cx);
                            }))
                            .child("Mở phiên"),
                    );
                }
                if has_rendered {
                    let key_rendered = toggle_key.clone();
                    links = links.child(
                        div()
                            .id(("wf-step-toggle-prompt", idx))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .hover(|s| s.text_color(p.text_primary))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.state.workflows.toggle_rendered_step(&key_rendered);
                                cx.notify();
                            }))
                            .child(if show_rendered {
                                "Ẩn prompt ▾"
                            } else {
                                "Xem prompt ▸"
                            }),
                    );
                }
                if has_output {
                    let key_output = toggle_key.clone();
                    links = links.child(
                        div()
                            .id(("wf-step-toggle-output", idx))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .hover(|s| s.text_color(p.text_primary))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.state.workflows.toggle_output_step(&key_output);
                                cx.notify();
                            }))
                            .child(if show_output {
                                "Ẩn kết quả ▾"
                            } else {
                                "Xem kết quả ▸"
                            }),
                    );
                }
                step_body = step_body.child(links);
            }

            if show_rendered && has_rendered {
                step_body = step_body.child(
                    div()
                        .w_full()
                        .mt(px(4.0))
                        .p(px(10.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_card)
                        .text_size(px(12.0))
                        .text_color(p.text_secondary)
                        .child(step.rendered_prompt.clone()),
                );
            }
            if show_output && has_output {
                step_body = step_body.child(
                    div()
                        .w_full()
                        .mt(px(4.0))
                        .p(px(10.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(Rgba {
                            a: 0.35,
                            ..p.accent_primary
                        })
                        .bg(Rgba {
                            a: 0.08,
                            ..p.accent_primary
                        })
                        .text_size(px(12.0))
                        .text_color(p.text_primary)
                        .child(step.output_summary.clone()),
                );
            }

            timeline = timeline.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .gap(px(12.0))
                    .child(gutter)
                    .child(step_body),
            );
        }

        let mut container = div()
            .relative()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(menu_open, |el| {
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        this.state.workflows.detail_menu_open = false;
                        this.state.workflows.pending_delete_run_id = None;
                        cx.notify();
                    }),
                )
            })
            .child(header)
            .child(scroll_body.child(timeline));

        if let Some(menu) = popover_menu {
            container = container.child(menu);
        }

        container
    }

    fn render_workflow_templates_tab(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ui = &self.state.workflows;
        let disabled = ui.offline_unavailable || ui.action_pending;

        let mut list = div()
            .id("wf-templates-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.wf_templates_scroll)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0));

        if ui.templates.is_empty() {
            return list.child(empty_state_card(
                "Chưa có Workflow Template nào. Bấm \"+ Tạo Template\" để tạo mẫu quy trình tái sử dụng.",
            ));
        }

        for (idx, tpl) in ui.templates.iter().enumerate() {
            let is_selected = ui.selected_template_id.as_deref() == Some(tpl.id.as_str());
            let pending_del = ui.pending_delete_template_id.as_deref() == Some(tpl.id.as_str());
            let sel_id = tpl.id.clone();

            let mut badges =
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(wf_compact_pill(
                        format!("{} bước", tpl.steps.len()),
                        WorkflowTone::Accent,
                        p,
                    ));
            if !tpl.default_project_name.trim().is_empty() {
                badges = badges.child(wf_compact_pill(
                    format!("Dự án: {}", tpl.default_project_name),
                    WorkflowTone::Neutral,
                    p,
                ));
            }
            if tpl.auto_approve {
                badges = badges.child(wf_compact_pill(
                    "Tự duyệt mặc định",
                    WorkflowTone::Positive,
                    p,
                ));
            }

            let mut actions = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
            if pending_del {
                let del_id = tpl.id.clone();
                actions = actions
                    .child(
                        wf_compact_button(
                            ("wf-tpl-del-confirm", idx),
                            "Xác nhận xóa",
                            false,
                            true,
                            disabled,
                            p,
                        )
                        .when(!disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.handle_wf_delete_template(del_id.clone(), cx);
                            }))
                        }),
                    )
                    .child(
                        wf_compact_button(
                            ("wf-tpl-del-cancel", idx),
                            "Hủy",
                            false,
                            false,
                            false,
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.state.workflows.pending_delete_template_id = None;
                                cx.notify();
                            },
                        )),
                    );
            } else {
                let run_tid = tpl.id.clone();
                let sched_tpl = tpl.clone();
                let edit_tid = tpl.id.clone();
                let req_del_tid = tpl.id.clone();
                actions = actions
                    .child(
                        wf_compact_button(
                            ("wf-tpl-run", idx),
                            "Chạy ngay",
                            true,
                            false,
                            disabled,
                            p,
                        )
                        .when(!disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _event, window, cx| {
                                cx.stop_propagation();
                                this.open_workflow_run_modal(
                                    Some(run_tid.clone()),
                                    None,
                                    window,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .child(
                        wf_compact_button(
                            ("wf-tpl-schedule", idx),
                            "Lập lịch",
                            false,
                            false,
                            disabled,
                            p,
                        )
                        .when(!disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _event, window, cx| {
                                cx.stop_propagation();
                                this.open_automation_job_editor_for_template(
                                    sched_tpl.clone(),
                                    window,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .child(
                        wf_compact_button(("wf-tpl-edit", idx), "Sửa", false, false, disabled, p)
                            .when(!disabled, |btn| {
                                btn.on_click(cx.listener(move |this, _event, window, cx| {
                                    cx.stop_propagation();
                                    this.open_workflow_template_modal(
                                        Some(edit_tid.clone()),
                                        window,
                                        cx,
                                    );
                                }))
                            }),
                    )
                    .child(
                        wf_compact_button(("wf-tpl-del", idx), "Xóa", false, true, disabled, p)
                            .when(!disabled, |btn| {
                                btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.state.workflows.pending_delete_template_id =
                                        Some(req_del_tid.clone());
                                    cx.notify();
                                }))
                            }),
                    );
            }

            let step_chain: Vec<String> = tpl
                .steps
                .iter()
                .enumerate()
                .map(|(s_idx, spec)| step_display_title(spec, s_idx))
                .collect();

            let mut card = div()
                .id(("wf-tpl-card", idx))
                .w_full()
                .p(px(14.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(if is_selected {
                    p.focus_ring
                } else {
                    p.border_hairline
                })
                .bg(p.bg_card)
                .hover(|style| style.bg(p.bg_raised))
                .cursor_pointer()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.state.workflows.select_template(Some(sel_id.clone()));
                    cx.notify();
                }))
                .child(
                    div()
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
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(tpl.name.clone()),
                                )
                                .when(!tpl.description.trim().is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(p.text_muted)
                                            .child(tpl.description.clone()),
                                    )
                                }),
                        )
                        .child(actions),
                )
                .child(badges);

            if !step_chain.is_empty() {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(step_chain.join("  →  ")),
                );
            }

            list = list.child(card);
        }

        list
    }

    /// Renders the thin Workflow Status Strip shown inside [`ChatViewMode::Chat`] when the active
    /// session is referenced by an active workflow run.
    pub(crate) fn render_chat_workflow_strip(
        &self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let run = self.state.active_workflow_for_session(session_id)?;
        let status_label = workflow_strip_status_label(run.status);
        let status_color = workflow_run_status_color(run.status);
        let progress = workflow_run_step_progress_label(run);
        let disabled =
            self.state.workflows.offline_unavailable || self.state.workflows.action_pending;

        let current_step_sid = run.current_session_id.trim();
        let jump_other_sid = (!current_step_sid.is_empty()
            && current_step_sid != session_id.trim()
            && self.session_exists_in_state(current_step_sid))
        .then(|| current_step_sid.to_string());

        let mut right = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if let Some(other_sid) = jump_other_sid {
            right = right.child(
                workflow_action_button(
                    "chat-wf-strip-jump-sess",
                    "Open Step Session",
                    0x1e3a8a,
                    0x1d4ed8,
                    0xdbeafe,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.handle_open_workflow_session(&other_sid, window, cx);
                })),
            );
        }

        if run.status == WorkflowRunStatus::Running {
            let pid = run.id.clone();
            right = right.child(
                workflow_action_button(
                    "chat-wf-strip-pause",
                    "Pause",
                    0x27272a,
                    0x3f3f46,
                    0xfcd34d,
                    disabled,
                    p,
                )
                .when(!disabled, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_wf_pause_run(pid.clone(), cx);
                    }))
                }),
            );
        } else if matches!(
            run.status,
            WorkflowRunStatus::Paused | WorkflowRunStatus::Failed
        ) {
            let rid = run.id.clone();
            right = right.child(
                workflow_action_button(
                    "chat-wf-strip-resume",
                    "Resume",
                    0x2563eb,
                    0x1d4ed8,
                    0xffffff,
                    disabled,
                    p,
                )
                .when(!disabled, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_wf_resume_run(
                            rid.clone(),
                            ResumeRunAction::Retry,
                            WorkflowRetrySessionMode::Reuse,
                            cx,
                        );
                    }))
                }),
            );
        }

        let open_run_id = run.id.clone();
        right = right.child(
            workflow_action_button(
                "chat-wf-strip-open",
                "Open Workflow",
                0x18181b,
                0x27272a,
                0xe4e4e7,
                false,
                p,
            )
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.handle_open_workflows(
                    WorkflowTab::Runs,
                    Some(open_run_id.clone()),
                    window,
                    cx,
                );
            })),
        );

        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(16.0))
                .py(px(7.0))
                .border_b_1()
                .border_color(rgb_alpha(status_color, 0x45))
                .bg(rgb_alpha(status_color, 0x14))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(workflow_badge(status_label, status_color, p))
                        .child(
                            div()
                                .min_w(px(0.0))
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child(format!("{} · {progress}", run.name)),
                        ),
                )
                .child(right),
        )
    }

    /// Renders the Composer lock quick-pause notice when `DisabledWorkflowLocked` is active.
    pub(crate) fn render_workflow_locked_notice(
        &self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let run = self.state.active_workflow_for_session(session_id)?;
        let disabled =
            self.state.workflows.offline_unavailable || self.state.workflows.action_pending;
        let run_id = run.id.clone();
        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(20.0))
                .py(px(7.0))
                .border_t_1()
                .border_color(p.accent_amber_border)
                .bg(p.accent_amber_surface)
                .child(
                    div()
                        .w_full()
                        .max_w(px(860.0))
                        .mx_auto()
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
                                .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                                .child("Workflow is running a step on this session — click Pause to send manual messages."),
                        )
                        .child(
                            workflow_action_button(
                                "composer-wf-quick-pause",
                                "Pause Workflow",
                                0x78350f,
                                0x92400e,
                                0xfef3c7,
                                disabled,
                                p,
                            )
                            .when(!disabled, |btn| {
                                btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.handle_wf_pause_run(run_id.clone(), cx);
                                }))
                            }),
                        ),
                ),
        )
    }

    /// Renders the inline `WorkflowCheckpointCard` (shared between `ChatViewMode::Chat` and `Workflows` detail).
    pub(crate) fn render_workflow_checkpoint_card(
        &self,
        run: &WorkflowRun,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ui = &self.state.workflows;
        let disabled = ui.offline_unavailable || ui.action_pending;
        let current_step = usize::try_from(run.current_step_index)
            .ok()
            .and_then(|idx| run.steps.get(idx));
        let cp_title = current_step
            .map(|st| {
                workflow_checkpoint_step_title(
                    &st.spec,
                    usize::try_from(run.current_step_index).unwrap_or(0),
                )
            })
            .unwrap_or_else(|| "Checkpoint Approval".to_string());
        let targets: Vec<(usize, String)> = WorkspaceState::checkpoint_retry_targets(run)
            .into_iter()
            .map(|(idx, fallback)| {
                let label = run
                    .steps
                    .get(idx)
                    .map(|st| workflow_checkpoint_step_title(&st.spec, idx))
                    .unwrap_or(fallback);
                (idx, label)
            })
            .collect();
        let selected_target =
            effective_checkpoint_retry_target(ui.checkpoint_retry_target_index, &targets);
        let retry_mode = ui.checkpoint_retry_mode;

        let prev_output = run
            .steps
            .get(..usize::try_from(run.current_step_index).unwrap_or(0))
            .and_then(|before| {
                before.iter().rev().find(|st| {
                    st.spec.kind == WorkflowStepKind::AgentPrompt
                        && !st.output_summary.trim().is_empty()
                })
            })
            .map(|st| st.output_summary.trim())
            .filter(|s| !s.is_empty());

        let mut card = div()
            .w_full()
            .p(px(if compact { 12.0 } else { 14.0 }))
            .rounded(px(10.0))
            .border_1()
            .border_color(crate::theme::status_tint_for_hex(0xf59e0b, 0.533, p))
            .bg(p.accent_amber_surface)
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
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .min_w(px(0.0))
                            .child(workflow_badge("Waiting for Approval", 0xf59e0b, p))
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(crate::theme::status_ink_for_hex(0xfef3c7, p))
                                    .child(cp_title),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                            .child(workflow_run_step_progress_label(run)),
                    ),
            );

        if let Some(output) = prev_output {
            card = card.child(
                div()
                    .w_full()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.bg_card)
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_muted)
                            .child("Previous Step Summary"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(truncate_chars(output, if compact { 220 } else { 500 })),
                    ),
            );
        }

        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(crate::theme::status_ink_for_hex(0xfde68a, p))
                        .child("Optional feedback / instructions for the next step:"),
                )
                .child(self.wf_checkpoint_note_input.clone()),
        );

        if !targets.is_empty() {
            let mut target_chips = div().flex().flex_wrap().items_center().gap(px(6.0));
            for (step_idx, label) in &targets {
                let is_picked = selected_target == Some(*step_idx);
                let picked_idx = *step_idx;
                target_chips = target_chips.child(
                    header_button(("wf-cp-target", picked_idx), label.clone(), is_picked, p)
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.state.workflows.checkpoint_retry_target_index = Some(picked_idx);
                            cx.notify();
                        })),
                );
            }

            let mode_row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Retry session mode:"),
                )
                .child(
                    header_button(
                        "wf-cp-mode-reuse",
                        "Reuse Session",
                        retry_mode == WorkflowRetrySessionMode::Reuse,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.workflows.checkpoint_retry_mode =
                            WorkflowRetrySessionMode::Reuse;
                        cx.notify();
                    })),
                )
                .child(
                    header_button(
                        "wf-cp-mode-new",
                        "New Session",
                        retry_mode == WorkflowRetrySessionMode::New,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.workflows.checkpoint_retry_mode = WorkflowRetrySessionMode::New;
                        cx.notify();
                    })),
                );

            card = card.child(
                div()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(crate::theme::status_tint_for_hex(0x141210, 0.16, p))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("To retry, choose a step to return to:"),
                    )
                    .child(target_chips)
                    .child(mode_row),
            );
        }

        let approve_rid = run.id.clone();
        let cancel_rid = run.id.clone();
        let mut actions = div().flex().flex_wrap().items_center().gap(px(8.0)).child(
            workflow_action_button(
                "wf-cp-approve-btn",
                "✓ Approve & Continue",
                0x16a34a,
                0x15803d,
                0xffffff,
                disabled,
                p,
            )
            .when(!disabled, |btn| {
                btn.on_click(cx.listener(move |this, _event, _window, cx| {
                    this.handle_wf_decide_checkpoint(
                        approve_rid.clone(),
                        CheckpointDecisionAction::Continue,
                        None,
                        WorkflowRetrySessionMode::Reuse,
                        cx,
                    );
                }))
            }),
        );

        if let Some(target_idx) = selected_target {
            let retry_rid = run.id.clone();
            actions = actions.child(
                workflow_action_button(
                    "wf-cp-retry-btn",
                    "↺ Retry Selected Step",
                    0x2563eb,
                    0x1d4ed8,
                    0xffffff,
                    disabled,
                    p,
                )
                .when(!disabled, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_wf_decide_checkpoint(
                            retry_rid.clone(),
                            CheckpointDecisionAction::Retry,
                            Some(target_idx),
                            retry_mode,
                            cx,
                        );
                    }))
                }),
            );
        }

        actions = actions.child(
            workflow_action_button(
                "wf-cp-cancel-btn",
                "■ Cancel Workflow",
                0x7f1d1d,
                0x991b1b,
                0xfecaca,
                disabled,
                p,
            )
            .when(!disabled, |btn| {
                btn.on_click(cx.listener(move |this, _event, _window, cx| {
                    this.handle_wf_decide_checkpoint(
                        cancel_rid.clone(),
                        CheckpointDecisionAction::Cancel,
                        None,
                        WorkflowRetrySessionMode::Reuse,
                        cx,
                    );
                }))
            }),
        );

        card.child(actions)
    }

    /// Renders the `WorkflowTemplateEditor` modal dialog using IME-safe `ComposerView` inputs.
    pub(crate) fn render_workflow_template_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let draft = &self.state.workflows.template_editor;
        let is_editing = draft.editing_template_id.is_some();
        let submitting = draft.submitting || self.state.workflows.action_pending;
        let projects =
            collect_workflow_project_options(&self.state.snapshot, &self.state.synthetic_sessions);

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
                    .child(if is_editing {
                        "Sửa Workflow Template"
                    } else {
                        "Tạo Workflow Template"
                    }),
            )
            .child(
                div()
                    .id("wf-tpl-modal-close")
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

        let mut project_chips = div().flex().flex_wrap().items_center().gap(px(6.0)).child(
            header_button(
                "wf-tpl-proj-none",
                "Không cố định",
                draft.default_project_name.trim().is_empty(),
                p,
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.state
                    .workflows
                    .template_editor
                    .default_project_name
                    .clear();
                this.dismiss_wf_step_mention_popup(cx);
                cx.notify();
            })),
        );
        let mut project_matched = false;
        for (idx, opt) in projects.iter().enumerate() {
            let is_picked = !draft.default_project_name.trim().is_empty()
                && normalize_project_key(&draft.default_project_name)
                    == normalize_project_key(&opt.project_name);
            if is_picked {
                project_matched = true;
            }
            let name = opt.project_name.clone();
            project_chips = project_chips.child(
                header_button(("wf-tpl-proj", idx), opt.project_name.clone(), is_picked, p)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.workflows.template_editor.default_project_name = name.clone();
                        this.dismiss_wf_step_mention_popup(cx);
                        cx.notify();
                    })),
            );
        }
        if !project_matched && !draft.default_project_name.trim().is_empty() {
            let current_name = draft.default_project_name.clone();
            project_chips = project_chips.child(
                header_button("wf-tpl-proj-custom", current_name.clone(), true, p).on_click(
                    cx.listener(move |this, _event, _window, cx| {
                        this.state.workflows.template_editor.default_project_name =
                            current_name.clone();
                        this.dismiss_wf_step_mention_popup(cx);
                        cx.notify();
                    }),
                ),
            );
        }

        let mut body = div()
            .w_full()
            .min_w_0()
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(12.0));

        if let Some(err) = draft.error.as_deref() {
            body = body.child(metadata_error_banner(err, p));
        }

        body = body
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Tên Template *"),
                    )
                    .child(self.wf_tpl_name_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Mô tả (tùy chọn)"),
                    )
                    .child(self.wf_tpl_desc_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Dự án mặc định"),
                    )
                    .child(project_chips),
            )
            .child(
                div().flex().items_center().gap(px(8.0)).child(
                    header_button(
                        "wf-tpl-auto-approve",
                        if draft.auto_approve {
                            "☑ Tự duyệt mặc định: Bật"
                        } else {
                            "☐ Tự duyệt mặc định: Tắt"
                        },
                        draft.auto_approve,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.workflows.template_editor.auto_approve =
                            !this.state.workflows.template_editor.auto_approve;
                        cx.notify();
                    })),
                ),
            )
            .child(self.render_workflow_step_editor_section(
                WorkflowStepEditorTarget::Template,
                submitting,
                cx,
            ));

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
                workflow_action_button(
                    "wf-tpl-cancel-btn",
                    "Hủy",
                    0x27272a,
                    0x3f3f46,
                    0xe4e4e7,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_active_modal(window, cx);
                })),
            )
            .child(
                workflow_action_button(
                    "wf-tpl-submit-btn",
                    if submitting {
                        "Đang lưu..."
                    } else if is_editing {
                        "Lưu thay đổi"
                    } else {
                        "Tạo Template"
                    },
                    0x2563eb,
                    0x1d4ed8,
                    0xffffff,
                    submitting,
                    p,
                )
                .when(!submitting, |btn| {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.submit_workflow_template_editor(window, cx);
                    }))
                }),
            );

        div()
            .id("workflow-template-editor-modal")
            .w(px(760.0))
            .max_w_full()
            .max_h(px(720.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("wf-tpl-modal-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&self.wf_modal_scroll)
                    .child(body),
            )
            .child(footer)
    }

    /// Renders the `WorkflowRunLauncher` modal dialog using IME-safe `ComposerView` inputs.
    pub(crate) fn render_workflow_run_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let draft = &self.state.workflows.run_launcher;
        let templates = &self.state.workflows.templates;
        let submitting = draft.submitting || self.state.workflows.action_pending;
        let projects =
            collect_workflow_project_options(&self.state.snapshot, &self.state.synthetic_sessions);
        let attachable = collect_workflow_attachable_sessions(
            &self.state,
            (!draft.workspace_path.trim().is_empty()).then_some(draft.workspace_path.as_str()),
            None,
        );
        let uses_vars = draft.uses_template_variables(templates);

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
                    .child("Chạy Workflow"),
            )
            .child(
                div()
                    .id("wf-run-modal-close")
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

        let mode_row = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                header_button(
                    "wf-run-mode-tpl",
                    "Từ Template",
                    draft.mode == WorkflowRunLauncherMode::FromTemplate,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    let first_tpl = this.state.workflows.templates.first().cloned();
                    this.state
                        .workflows
                        .run_launcher
                        .select_template(first_tpl.as_ref());
                    cx.notify();
                })),
            )
            .child(
                header_button(
                    "wf-run-mode-custom",
                    "Tạo bước nhanh",
                    draft.mode == WorkflowRunLauncherMode::Custom,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.workflows.run_launcher.select_template(None);
                    this.sync_workflow_step_inputs_to_active_step(cx);
                    cx.notify();
                })),
            );

        let mut body = div()
            .w_full()
            .min_w_0()
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(mode_row);

        if let Some(err) = draft.error.as_deref() {
            body = body.child(metadata_error_banner(err, p));
        }

        if draft.mode == WorkflowRunLauncherMode::FromTemplate {
            let mut tpl_chips = div().flex().flex_wrap().items_center().gap(px(6.0));
            if templates.is_empty() {
                tpl_chips = tpl_chips.child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Chưa có template nào — hãy chuyển sang \"Tạo bước nhanh\" hoặc tạo Template trước."),
                );
            } else {
                for (idx, tpl) in templates.iter().enumerate() {
                    let picked = draft.template_id.as_deref() == Some(tpl.id.as_str());
                    let tpl_clone = tpl.clone();
                    tpl_chips = tpl_chips.child(
                        header_button(("wf-run-pick-tpl", idx), tpl.name.clone(), picked, p)
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.state
                                    .workflows
                                    .run_launcher
                                    .select_template(Some(&tpl_clone));
                                cx.notify();
                            })),
                    );
                }
            }
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Chọn Template"),
                    )
                    .child(tpl_chips),
            );
        }

        let mut proj_chips = div().flex().flex_wrap().items_center().gap(px(6.0));
        if projects.is_empty() {
            proj_chips = proj_chips.child(
                div()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child("Chưa có thư mục dự án khả dụng."),
            );
        } else {
            let selected_ws_norm = normalize_project_path_for_compare(&draft.workspace_path);
            for (idx, opt) in projects.iter().enumerate() {
                let picked =
                    normalize_project_path_for_compare(&opt.workspace_path) == selected_ws_norm;
                let proj_name = opt.project_name.clone();
                let ws_path = opt.workspace_path.clone();
                proj_chips = proj_chips.child(
                    header_button(
                        ("wf-run-pick-proj", idx),
                        opt.project_name.clone(),
                        picked,
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state
                            .workflows
                            .run_launcher
                            .select_workspace(proj_name.clone(), ws_path.clone());
                        cx.notify();
                    })),
                );
            }
        }
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_secondary)
                        .child("Dự án (Workspace) *"),
                )
                .child(proj_chips)
                .when(!draft.workspace_path.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(draft.workspace_path.clone()),
                    )
                }),
        );

        let mut attach_chips = div().flex().flex_wrap().items_center().gap(px(6.0)).child(
            header_button(
                "wf-run-attach-none",
                "Không gắn (chạy độc lập)",
                draft.attach_session_id.is_none(),
                p,
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.state.workflows.run_launcher.set_attach_session(None);
                cx.notify();
            })),
        );
        for (idx, sess_opt) in attachable.iter().take(12).enumerate() {
            let picked = draft.attach_session_id.as_deref() == Some(sess_opt.id.as_str());
            let blocked = sess_opt.disabled_reason.is_some();
            let sid = sess_opt.id.clone();
            let label = format!(
                "{} · {}",
                truncate_chars(&sess_opt.title, 26),
                sess_opt.status_hint
            );
            attach_chips = attach_chips.child(
                workflow_action_button(
                    ("wf-run-attach-sess", idx),
                    label,
                    if picked { 0x2563eb } else { 0x27272a },
                    if picked { 0x1d4ed8 } else { 0x3f3f46 },
                    if picked { 0xffffff } else { 0xd4d4d8 },
                    blocked && !picked,
                    p,
                )
                .when(!blocked || picked, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        let found = this
                            .state
                            .snapshot
                            .sessions
                            .iter()
                            .find(|s| s.id == sid)
                            .or_else(|| this.state.synthetic_sessions.get(&sid))
                            .cloned();
                        this.state
                            .workflows
                            .run_launcher
                            .set_attach_session(found.as_ref());
                        cx.notify();
                    }))
                }),
            );
        }

        body = body
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Tên Run (tùy chọn)"),
                    )
                    .child(self.wf_run_name_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Gắn vào phiên hiện có (tùy chọn — tự đợi nếu phiên đang chạy)"),
                    )
                    .child(attach_chips),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Tiêu đề phiên mới (tùy chọn)"),
                    )
                    .child(self.wf_run_session_title_input.clone()),
            )
            .child(
                div()
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(if uses_vars {
                        p.focus_ring
                    } else {
                        p.border_hairline
                    })
                    .bg(p.bg_card)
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
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_secondary)
                                    .child("Biến đầu vào {{title}} & {{description}}"),
                            )
                            .when(uses_vars, |el| {
                                el.child(workflow_badge("Đang dùng trong prompt", 0x3b82f6, p))
                            }),
                    )
                    .child(self.wf_run_input_title_input.clone())
                    .child(self.wf_run_input_desc_input.clone()),
            )
            .child(
                div().flex().items_center().child(
                    header_button(
                        "wf-run-auto-approve",
                        if draft.auto_approve {
                            "☑ Tự duyệt (Auto-Approve): Bật"
                        } else {
                            "☐ Tự duyệt (Auto-Approve): Tắt"
                        },
                        draft.auto_approve,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.workflows.run_launcher.auto_approve =
                            !this.state.workflows.run_launcher.auto_approve;
                        cx.notify();
                    })),
                ),
            );

        if draft.mode == WorkflowRunLauncherMode::Custom {
            body = body.child(self.render_workflow_step_editor_section(
                WorkflowStepEditorTarget::CustomRun,
                submitting,
                cx,
            ));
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
                workflow_action_button(
                    "wf-run-cancel-btn",
                    "Hủy",
                    0x27272a,
                    0x3f3f46,
                    0xe4e4e7,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_active_modal(window, cx);
                })),
            )
            .child(
                workflow_action_button(
                    "wf-run-submit-btn",
                    if submitting {
                        "Đang khởi chạy..."
                    } else {
                        "▶ Bắt đầu chạy"
                    },
                    0x2563eb,
                    0x1d4ed8,
                    0xffffff,
                    submitting,
                    p,
                )
                .when(!submitting, |btn| {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.submit_workflow_run_launcher(window, cx);
                    }))
                }),
            );

        div()
            .id("workflow-run-launcher-modal")
            .w(px(760.0))
            .max_w_full()
            .max_h(px(720.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("wf-run-modal-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&self.wf_modal_scroll)
                    .child(body),
            )
            .child(footer)
    }

    /// Renders the `WorkflowAttachEditor` modal dialog for editing chained Composer steps.
    pub(crate) fn render_workflow_attach_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let composer_prompt = self.composer.read(cx).content().to_string();
        let trimmed_prompt = composer_prompt.trim();
        let has_composer_attachments = !crate::view::ready_prompt_attachments(
            &crate::view::composer_attachment_items_for_state(&self.state),
        )
        .is_empty();
        let attach = self.state.workflows.attach.as_ref();
        let title_label = attach
            .and_then(|a| a.template_name.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("Chain next steps")
            .to_string();
        let preview_count = attach
            .map(|a| {
                a.preview_steps(&composer_prompt, has_composer_attachments)
                    .len()
            })
            .unwrap_or(0);
        let step_count_label = if preview_count == 1 {
            "1 step".to_string()
        } else {
            format!("{preview_count} steps")
        };
        let show_combine_toggle =
            attach.is_some_and(|a| a.should_show_combine_toggle(&composer_prompt));
        let is_append = attach.is_none_or(|a| a.combine_mode == WorkflowAttachCombineMode::Append);
        let show_quick_queue = attach.is_some() && trimmed_prompt.is_empty();
        let quick_queue_disabled = self.wf_attach_submit_in_flight
            || self.state.workflows.action_pending
            || is_workflow_attach_disabled(&self.state);
        let quick_queue_label = if is_active_session_busy_for_workflow(&self.state) {
            "▶ Queue now"
        } else {
            "▶ Run now"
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
                    .items_center()
                    .gap(px(8.0))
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
                            .child("⛓"),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(title_label),
                    )
                    .child(workflow_badge(step_count_label, 0x64748b, p)),
            )
            .child(
                div()
                    .id("wf-attach-modal-close")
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

        let mut body = div()
            .w_full()
            .min_w_0()
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(12.0));

        if show_combine_toggle {
            body = body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        header_button(
                            "wf-attach-modal-mode-append",
                            "Append after request",
                            is_append,
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                if let Some(draft) = &mut this.state.workflows.attach {
                                    draft.combine_mode = WorkflowAttachCombineMode::Append;
                                    draft.error = None;
                                    cx.notify();
                                }
                            },
                        )),
                    )
                    .child(
                        header_button(
                            "wf-attach-modal-mode-vars",
                            "Fill into template",
                            !is_append,
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                if let Some(draft) = &mut this.state.workflows.attach {
                                    draft.combine_mode = WorkflowAttachCombineMode::TemplateVars;
                                    draft.error = None;
                                    cx.notify();
                                }
                            },
                        )),
                    ),
            );
        }

        if let Some(err) = attach.and_then(|a| a.error.as_deref()) {
            body = body.child(metadata_error_banner(err, p));
        }
        if attach.is_some() {
            body = body.child(self.render_workflow_step_editor_section(
                WorkflowStepEditorTarget::Attach,
                false,
                cx,
            ));
        }

        let mut footer_right = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                workflow_action_button(
                    "wf-attach-cancel-btn",
                    "Huỷ",
                    0x27272a,
                    0x3f3f46,
                    0xe4e4e7,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_active_modal(window, cx);
                })),
            )
            .child(
                workflow_action_button(
                    "wf-attach-editor-save",
                    "Done",
                    if show_quick_queue { 0x27272a } else { 0x2563eb },
                    if show_quick_queue { 0x3f3f46 } else { 0x1d4ed8 },
                    if show_quick_queue { 0xe4e4e7 } else { 0xffffff },
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.save_workflow_attach_editor(window, cx);
                })),
            );

        if show_quick_queue {
            footer_right = footer_right.child(
                workflow_action_button(
                    "wf-attach-editor-quick-run",
                    quick_queue_label,
                    0x2563eb,
                    0x1d4ed8,
                    0xffffff,
                    quick_queue_disabled,
                    p,
                )
                .when(!quick_queue_disabled, |btn| {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.quick_run_workflow_attach_editor(window, cx);
                    }))
                }),
            );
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
            .justify_between()
            .gap(px(8.0))
            .child(
                workflow_action_button(
                    "wf-attach-editor-save-template",
                    "Save template",
                    0x27272a,
                    0x3f3f46,
                    0xe4e4e7,
                    attach.is_none(),
                    p,
                )
                .when(attach.is_some(), |btn| {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.open_workflow_template_modal_from_attach(window, cx);
                    }))
                }),
            )
            .child(footer_right);

        div()
            .id("workflow-attach-editor-modal")
            .w(px(760.0))
            .max_w_full()
            .max_h(px(720.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("wf-attach-modal-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&self.wf_modal_scroll)
                    .child(body),
            )
            .child(footer)
    }

    fn render_workflow_run_editor_section(&self, run: &WorkflowRun, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ui = &self.state.workflows;
        let Some(editor) = ui.run_editor.as_ref().filter(|ed| ed.run_id == run.id) else {
            return div();
        };
        let submitting = editor.submitting || ui.action_pending;
        let save_disabled = submitting || ui.offline_unavailable;

        let projects =
            collect_workflow_project_options(&self.state.snapshot, &self.state.synthetic_sessions);
        let selected_ws_norm = normalize_project_path_for_compare(&editor.workspace_path);

        let mut proj_chips = div().flex().flex_wrap().items_center().gap(px(6.0));
        for (idx, opt) in projects.iter().enumerate() {
            let picked =
                normalize_project_path_for_compare(&opt.workspace_path) == selected_ws_norm;
            let proj_name = opt.project_name.clone();
            let ws_path = opt.workspace_path.clone();
            let chip_id = SharedString::from(format!("wf-run-editor-workspace-{idx}"));
            proj_chips = proj_chips.child(
                header_button(chip_id, opt.project_name.clone(), picked, p).when(
                    !submitting,
                    |btn| {
                        btn.on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_wf_run_editor_select_project(
                                proj_name.clone(),
                                ws_path.clone(),
                                cx,
                            );
                        }))
                    },
                ),
            );
        }

        let start = WorkflowEngine::find_editable_step_start_index(run).min(run.steps.len());
        let locked_run_steps = &run.steps[..start];
        let mut locked_list = div().flex().flex_col().gap(px(4.0));
        if editor.locked_steps.is_empty() {
            locked_list = locked_list.child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Chưa có bước nào bị khoá."),
            );
        } else {
            for (idx, locked) in editor.locked_steps.iter().enumerate() {
                let status = locked_run_steps
                    .get(idx)
                    .map(|step| step.status)
                    .unwrap_or(WorkflowStepStatus::Completed);
                let title = step_display_title(&locked.to_spec(), idx);
                locked_list = locked_list.child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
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
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(format!("#{}", idx.saturating_add(1))),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(p.text_secondary)
                                        .child(title),
                                ),
                        )
                        .child(workflow_badge(
                            workflow_step_status_label(status),
                            workflow_step_status_color(status),
                            p,
                        )),
                );
            }
        }

        let mut card = div()
            .w_full()
            .p(px(14.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.focus_ring)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Sửa bước & Dự án thực thi"),
                    )
                    .child(
                        workflow_action_button(
                            "wf-run-editor-close",
                            "✕",
                            0x18181b,
                            0x27272a,
                            0xa1a1aa,
                            submitting,
                            p,
                        )
                        .when(!submitting, |btn| {
                            btn.on_click(cx.listener(|this, _event, window, cx| {
                                this.handle_wf_run_editor_cancel(window, cx);
                            }))
                        }),
                    ),
            );

        if let Some(err) = editor.error.as_deref() {
            card = card.child(metadata_error_banner(err, p));
        }

        let mut project_block = div().flex().flex_col().gap(px(6.0)).child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_secondary)
                        .child("Execution project"),
                )
                .when(editor.is_workspace_dirty(run), |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                            .child("Sẽ cập nhật sau khi lưu bước"),
                    )
                }),
        );
        if !projects.is_empty() {
            project_block = project_block.child(proj_chips);
        }
        project_block = project_block.child(self.wf_run_editor_workspace_input.clone());

        let locked_block = div()
            .p(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child(format!("Locked steps ({})", editor.locked_steps.len())),
            )
            .child(locked_list);

        let footer = div()
            .pt(px(4.0))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(
                workflow_action_button(
                    "wf-run-editor-cancel",
                    "Huỷ",
                    0x27272a,
                    0x3f3f46,
                    0xe4e4e7,
                    submitting,
                    p,
                )
                .when(!submitting, |btn| {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.handle_wf_run_editor_cancel(window, cx);
                    }))
                }),
            )
            .child(
                workflow_action_button(
                    "wf-run-editor-save",
                    if submitting {
                        "Đang lưu..."
                    } else {
                        "Lưu thay đổi"
                    },
                    0x2563eb,
                    0x1d4ed8,
                    0xffffff,
                    save_disabled,
                    p,
                )
                .when(!save_disabled, |btn| {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.handle_wf_run_editor_save(window, cx);
                    }))
                }),
            );

        card.child(project_block)
            .child(locked_block)
            .child(self.render_workflow_step_editor_section(
                WorkflowStepEditorTarget::RunEditor,
                submitting,
                cx,
            ))
            .child(footer)
    }

    pub(crate) fn render_workflow_step_editor_section(
        &self,
        target: WorkflowStepEditorTarget,
        submitting: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let (steps, active_idx, step_number_offset) = self.wf_step_editor_steps(target);
        let expanded_idx = if self.state.workflows.step_editor_collapsed {
            None
        } else {
            (active_idx < steps.len()).then_some(active_idx)
        };
        let can_remove = steps.len() > 1
            || (target == WorkflowStepEditorTarget::RunEditor
                && step_number_offset > 0
                && !steps.is_empty())
            || (target == WorkflowStepEditorTarget::AutomationFollowUp && !steps.is_empty());
        let add_disabled = submitting
            || (target == WorkflowStepEditorTarget::AutomationFollowUp
                && steps.len() >= MAX_AUTOMATION_FOLLOW_UP_STEPS);
        let show_task_status_option = target == WorkflowStepEditorTarget::Template;

        let mut active_inspector: Option<Div> = None;
        if let Some(exp_idx) = expanded_idx
            && let Some(active_step) = steps.get(exp_idx)
        {
            let mut inspector = div()
                .pt(px(10.0))
                .mt(px(8.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child("Tiêu đề bước (tùy chọn)"),
                        )
                        .child(self.wf_step_title_input.clone()),
                );

            if active_step.kind == WorkflowStepKind::AgentPrompt {
                let modes = allowed_session_modes_for_step_editor(target);
                let mut mode_chips = div().flex().flex_wrap().items_center().gap(px(6.0));
                for (m_idx, mode) in modes.iter().copied().enumerate() {
                    let picked = active_step.session_mode == mode;
                    mode_chips = mode_chips.child(
                        header_button(
                            ("wf-step-mode", m_idx),
                            workflow_session_mode_label(mode),
                            picked,
                            p,
                        )
                        .when(!submitting, |btn| {
                            btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                this.handle_wf_step_set_mode(target, active_idx, mode, cx);
                            }))
                        }),
                    );
                }

                let existing_session_section: Option<Div> = if matches!(
                    target,
                    WorkflowStepEditorTarget::Attach
                        | WorkflowStepEditorTarget::RunEditor
                        | WorkflowStepEditorTarget::AutomationFollowUp
                ) && active_step.session_mode
                    == WorkflowSessionMode::Existing
                {
                    let workspace_filter = match target {
                        WorkflowStepEditorTarget::Attach => {
                            active_attach_workspace_filter(&self.state)
                        }
                        WorkflowStepEditorTarget::RunEditor => self
                            .state
                            .workflows
                            .run_editor
                            .as_ref()
                            .map(|ed| ed.workspace_path.trim())
                            .filter(|ws| !ws.is_empty()),
                        WorkflowStepEditorTarget::AutomationFollowUp => self
                            .state
                            .automations
                            .editor
                            .as_ref()
                            .map(|ed| ed.workspace_path.trim())
                            .filter(|ws| !ws.is_empty()),
                        _ => None,
                    };
                    let exclude_session_id = if target == WorkflowStepEditorTarget::Attach {
                        composer_attach_exclude_session_id(&self.state)
                    } else {
                        None
                    };
                    let attachable = collect_workflow_attachable_sessions(
                        &self.state,
                        workspace_filter,
                        exclude_session_id,
                    );
                    let list_id = if target == WorkflowStepEditorTarget::RunEditor {
                        "wf-run-editor-target-session"
                    } else {
                        "wf-step-target-sessions-scroll"
                    };
                    let mut list = div()
                        .id(list_id)
                        .w_full()
                        .max_h(px(164.0))
                        .overflow_y_scroll()
                        .overflow_x_hidden()
                        .flex()
                        .flex_col()
                        .gap(px(4.0));
                    if attachable.is_empty() {
                        list = list.child(
                            div()
                                .px(px(8.0))
                                .py(px(6.0))
                                .text_xs()
                                .text_color(p.text_muted)
                                .child("Không có phiên Antigravity đơn có workspace phù hợp."),
                        );
                    } else {
                        for (s_idx, sess_opt) in attachable.iter().enumerate() {
                            let picked = active_step.target_session_id.trim() == sess_opt.id;
                            let blocked = sess_opt.disabled_reason.is_some();
                            let row_disabled = submitting || blocked;
                            let sid = sess_opt.id.clone();
                            let status_text: SharedString = match sess_opt.disabled_reason {
                                Some(reason) if reason != sess_opt.status_hint => {
                                    format!("{} · {reason}", sess_opt.status_hint).into()
                                }
                                _ => sess_opt.status_hint.into(),
                            };

                            let mut left = div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if row_disabled {
                                            p.text_muted
                                        } else if picked {
                                            p.btn_primary_ink
                                        } else {
                                            p.text_secondary
                                        })
                                        .child(truncate_chars(&sess_opt.title, 34)),
                                );
                            if !sess_opt.project_name.trim().is_empty() {
                                left = left.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(format!("· {}", sess_opt.project_name.trim())),
                                );
                            }

                            let row_id = if target == WorkflowStepEditorTarget::RunEditor {
                                ("wf-run-editor-target-session-item", s_idx)
                            } else {
                                ("wf-step-target-session", s_idx)
                            };
                            let mut row = div()
                                .id(row_id)
                                .w_full()
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(if picked {
                                    p.focus_ring
                                } else {
                                    p.border_hairline
                                })
                                .bg(if picked {
                                    crate::theme::status_tint_for_hex(0x2563eb, 0.149, p)
                                } else if row_disabled {
                                    p.bg_card
                                } else {
                                    p.bg_raised
                                })
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(left)
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(if blocked {
                                                    crate::theme::status_ink_for_hex(0xfca5a5, p)
                                                } else if picked {
                                                    crate::theme::status_ink_for_hex(0x93c5fd, p)
                                                } else {
                                                    p.text_muted
                                                })
                                                .child(status_text),
                                        )
                                        .when(picked, |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(crate::theme::status_ink_for_hex(
                                                        0x93c5fd, p,
                                                    ))
                                                    .child("✓"),
                                            )
                                        }),
                                );

                            if !row_disabled {
                                row = row
                                    .hover(move |style| {
                                        style.bg(if picked {
                                            crate::theme::status_tint_for_hex(0x2563eb, 0.212, p)
                                        } else {
                                            p.bg_hover
                                        })
                                    })
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _event, _window, cx| {
                                        this.handle_wf_step_set_target_session(
                                            target,
                                            active_idx,
                                            sid.clone(),
                                            cx,
                                        );
                                    }));
                            }
                            list = list.child(row);
                        }
                    }

                    let mut box_div = div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child("Chọn phiên đích *"),
                        )
                        .child(list);
                    if active_step.target_session_id.trim().is_empty() {
                        box_div = box_div.child(
                            div()
                                .text_xs()
                                .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                                .child("Vui lòng chọn một phiên đích cho bước Phiên chỉ định."),
                        );
                    }
                    Some(box_div)
                } else {
                    None
                };

                let mut var_chips = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().text_xs().text_color(p.text_muted).child("Chèn biến:"));
                for (v_idx, var_token) in WORKFLOW_TEMPLATE_VARIABLES.iter().enumerate() {
                    let token = (*var_token).to_string();
                    var_chips = var_chips.child(
                        workflow_action_button(
                            ("wf-step-var", v_idx),
                            *var_token,
                            0x18181b,
                            0x27272a,
                            0x93c5fd,
                            submitting,
                            p,
                        )
                        .when(!submitting, |btn| {
                            btn.on_click(cx.listener(move |this, _event, window, cx| {
                                this.handle_wf_step_insert_var(
                                    target, active_idx, &token, window, cx,
                                );
                            }))
                        }),
                    );
                }

                let mut model_chips = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Model (tùy chọn):"),
                    )
                    .child(
                        header_button(
                            "wf-step-model-default",
                            "Mặc định",
                            active_step.model.trim().is_empty(),
                            p,
                        )
                        .when(!submitting, |btn| {
                            btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                this.handle_wf_step_set_model(
                                    target,
                                    active_idx,
                                    String::new(),
                                    cx,
                                );
                            }))
                        }),
                    );
                for (m_idx, info) in self.state.available_models.iter().enumerate() {
                    let mid = info.id.clone();
                    let label = if info.name.trim().is_empty() {
                        info.id.clone()
                    } else {
                        info.name.clone()
                    };
                    let picked = active_step.model.trim() == mid.trim();
                    model_chips = model_chips.child(
                        header_button(("wf-step-model", m_idx), label, picked, p).when(
                            !submitting,
                            |btn| {
                                btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.handle_wf_step_set_model(
                                        target,
                                        active_idx,
                                        mid.clone(),
                                        cx,
                                    );
                                }))
                            },
                        ),
                    );
                }
                let custom_model = active_step.model.trim();
                if !custom_model.is_empty()
                    && !self
                        .state
                        .available_models
                        .iter()
                        .any(|info| info.id.trim() == custom_model)
                {
                    let preserved = custom_model.to_string();
                    model_chips = model_chips.child(
                        header_button("wf-step-model-custom", preserved.clone(), true, p).when(
                            !submitting,
                            |btn| {
                                btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.handle_wf_step_set_model(
                                        target,
                                        active_idx,
                                        preserved.clone(),
                                        cx,
                                    );
                                }))
                            },
                        ),
                    );
                }

                inspector = inspector
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child("Chế độ phiên"),
                            )
                            .child(mode_chips),
                    )
                    .when_some(existing_session_section, |el, sec| el.child(sec))
                    .child(if active_step.session_mode == WorkflowSessionMode::Existing {
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Bước Phiên chỉ định sẽ tiếp tục dùng model hiện có của phiên đích.")
                    } else {
                        model_chips
                    })
                    .child(var_chips)
                    .child({
                        let mut prompt_box = div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child("Prompt cho Agent *"),
                            )
                            .child(self.wf_step_prompt_input.clone());
                        // Stage 2E-2: file/image drag-and-drop onto the step
                        // prompt card (`Full` uploads, `WorkspaceOnly` notice).
                        if target.attachment_mode() != WorkflowStepAttachmentMode::None
                            && !submitting
                        {
                            prompt_box = prompt_box.on_drop(cx.listener(
                                |this, paths: &ExternalPaths, _window, cx| {
                                    this.handle_wf_step_file_drop(paths.paths().to_vec(), cx);
                                },
                            ));
                        }
                        prompt_box
                    })
                    .when_some(
                        self.render_wf_step_mention_popup(cx),
                        |el, popup| el.child(popup),
                    )
                    .when_some(
                        self.render_wf_step_attachment_section(target, cx),
                        |el, section| el.child(section),
                    );
            } else if active_step.kind == WorkflowStepKind::UpdateTaskStatus {
                let target_status = if active_step.target_status.trim().is_empty() {
                    "review"
                } else {
                    active_step.target_status.trim()
                };
                inspector = inspector.child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(format!(
                            "Bước này sẽ chuyển Task liên kết sang trạng thái \"{target_status}\" (tự bỏ qua nếu không có Task liên kết)."
                        )),
                );
            } else if active_step.kind == WorkflowStepKind::RunScript {
                let ws_path = self
                    .state
                    .active_session()
                    .map(|s| s.workspace_path.as_str())
                    .unwrap_or(self.state.default_workspace_dir.as_str());
                let scripts = self.state.scripts.visible_scripts(ws_path);
                let mut chips = div().flex().flex_wrap().gap(px(6.0));
                for def in &scripts {
                    let selected = active_step.script_id == def.id;
                    let sid = def.id.clone();
                    let scmd = def.command.clone();
                    let stimeout = def.timeout_secs;
                    chips = chips.child(
                        workflow_action_button(
                            SharedString::from(format!("wf-step-script-{active_idx}-{}", def.id)),
                            def.name.clone(),
                            if selected { 0x0284c7 } else { 0x27272a },
                            if selected { 0x0369a1 } else { 0x3f3f46 },
                            if selected { 0xffffff } else { 0xe4e4e7 },
                            false,
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.handle_wf_step_set_script(
                                    target,
                                    active_idx,
                                    sid.clone(),
                                    scmd.clone(),
                                    stimeout,
                                    cx,
                                );
                            },
                        )),
                    );
                }
                if scripts.is_empty() {
                    inspector =
                        inspector.child(div().text_xs().text_color(p.text_muted).child(
                            "Chưa có script nào. Mở Cmd+K → Scripts (0-token) để tạo trước.",
                        ));
                } else {
                    inspector = inspector.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .child("Chọn script (0-token):"),
                            )
                            .child(chips),
                    );
                }
                let preview = if !active_step.script_command.trim().is_empty() {
                    Some(active_step.script_command.trim().to_string())
                } else {
                    scripts
                        .iter()
                        .find(|s| s.id == active_step.script_id)
                        .map(|s| s.command.clone())
                };
                if let Some(cmd) = preview {
                    inspector = inspector.child(
                        div()
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(cmd),
                    );
                }
            } else {
                inspector = inspector.child(
                    div()
                        .text_xs()
                        .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                        .child("Bước Checkpoint sẽ tạm dừng workflow để bạn duyệt hoặc nhập ghi chú cho các bước sau."),
                );
            }

            active_inspector = Some(inspector);
        }

        let mut step_list = div().flex().flex_col().gap(px(4.0));
        if steps.is_empty() {
            step_list = step_list.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(
                        "Chưa có bước phía sau — chọn nút thêm bước ở bên dưới để tạo bước mới.",
                    ),
            );
        }

        for (idx, step) in steps.iter().enumerate() {
            let is_expanded = expanded_idx == Some(idx);
            let step_num = step_number_offset.saturating_add(idx).saturating_add(1);
            let (primary_preview, secondary_preview, is_incomplete) = step_card_preview_texts(step);
            let (kind_badge, kind_color) = match step.kind {
                WorkflowStepKind::AgentPrompt => match step.session_mode {
                    WorkflowSessionMode::Continue => ("Tiếp tục phiên", 0x3b82f6),
                    WorkflowSessionMode::New => ("Phiên mới", 0x8b5cf6),
                    WorkflowSessionMode::NewSub => ("Phiên con", 0x06b6d4),
                    WorkflowSessionMode::Existing => ("Phiên chỉ định", 0x10b981),
                },
                WorkflowStepKind::Checkpoint => ("Checkpoint", 0xf59e0b),
                WorkflowStepKind::UpdateTaskStatus => ("Task", 0x64748b),
                WorkflowStepKind::EvaluateResult => ("Evaluate", 0x10b981),
                WorkflowStepKind::RunScript => ("Script", 0x0ea5e9),
            };
            let model_badge = if step.kind == WorkflowStepKind::AgentPrompt
                && step.session_mode != WorkflowSessionMode::Existing
                && !step.model.trim().is_empty()
            {
                Some(truncate_chars(step.model.trim(), 24))
            } else {
                None
            };

            let move_up_disabled = submitting || idx == 0;
            let move_down_disabled = submitting || idx.saturating_add(1) >= steps.len();
            let remove_disabled = submitting || !can_remove;

            let row_controls = div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .flex_shrink_0()
                .child(
                    workflow_action_button(
                        ("wf-step-up", idx),
                        "↑",
                        0x27272a,
                        0x3f3f46,
                        0xe4e4e7,
                        move_up_disabled,
                        p,
                    )
                    .when(!move_up_disabled, |btn| {
                        btn.on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.handle_wf_step_move(target, idx, true, cx);
                        }))
                    }),
                )
                .child(
                    workflow_action_button(
                        ("wf-step-down", idx),
                        "↓",
                        0x27272a,
                        0x3f3f46,
                        0xe4e4e7,
                        move_down_disabled,
                        p,
                    )
                    .when(!move_down_disabled, |btn| {
                        btn.on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.handle_wf_step_move(target, idx, false, cx);
                        }))
                    }),
                )
                .child(
                    workflow_action_button(
                        ("wf-step-remove", idx),
                        "✕",
                        0x2a1215,
                        0x7f1d1d,
                        0xfca5a5,
                        remove_disabled,
                        p,
                    )
                    .when(!remove_disabled, |btn| {
                        btn.on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.handle_wf_step_remove(target, idx, cx);
                        }))
                    }),
                );

            let mut badge_row = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .child(workflow_badge(kind_badge, kind_color, p));
            if let Some(model_label) = model_badge {
                badge_row = badge_row.child(workflow_badge(model_label, 0x64748b, p));
            }

            let mut summary_col = div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(badge_row)
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_incomplete {
                            p.text_muted
                        } else {
                            p.text_primary
                        })
                        .child(primary_preview),
                );
            if !is_expanded && let Some(sub) = secondary_preview {
                summary_col = summary_col.child(
                    div()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child(sub),
                );
            }

            let card_header = div()
                .id(("wf-step-item", idx))
                .w_full()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.handle_wf_step_select(target, idx, cx);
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
                                .flex_shrink_0()
                                .w(px(22.0))
                                .h(px(22.0))
                                .rounded(px(999.0))
                                .border_1()
                                .border_color(if is_expanded {
                                    p.focus_ring
                                } else {
                                    p.border_hairline
                                })
                                .bg(if is_expanded {
                                    crate::theme::status_tint_for_hex(0x2563eb, 0.20, p)
                                } else {
                                    p.bg_card
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_expanded {
                                    crate::theme::status_ink_for_hex(0x93c5fd, p)
                                } else {
                                    p.text_secondary
                                })
                                .child(format!("{step_num}")),
                        )
                        .child(summary_col)
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(if is_expanded { "▾" } else { "▸" }),
                        ),
                )
                .child(row_controls);

            let mut card = div()
                .w_full()
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(if is_expanded {
                    p.focus_ring
                } else if is_incomplete {
                    crate::theme::status_tint_for_hex(0xf59e0b, 0.40, p)
                } else {
                    p.border_hairline
                })
                .bg(if is_expanded {
                    crate::theme::status_tint_for_hex(0x2563eb, 0.06, p)
                } else {
                    p.bg_raised
                })
                .flex()
                .flex_col()
                .child(card_header);

            if is_expanded && let Some(inspector) = active_inspector.take() {
                card = card.child(inspector);
            }

            step_list = step_list.child(card);

            if idx.saturating_add(1) < steps.len() {
                step_list = step_list.child(
                    div()
                        .w_full()
                        .py(px(1.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("↓"),
                );
            }
        }

        let mut add_bar = div()
            .pt(px(4.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                workflow_action_button(
                    "wf-step-add-continue",
                    "+ Continue session",
                    0x1e3a8a,
                    0x1d4ed8,
                    0xdbeafe,
                    add_disabled,
                    p,
                )
                .when(!add_disabled, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_wf_step_add(
                            target,
                            WorkflowStepKind::AgentPrompt,
                            WorkflowSessionMode::Continue,
                            cx,
                        );
                    }))
                }),
            )
            .child(
                workflow_action_button(
                    "wf-step-add-new-session",
                    "+ Open new session",
                    0x3b1d6e,
                    0x6d28d9,
                    0xede9fe,
                    add_disabled,
                    p,
                )
                .when(!add_disabled, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_wf_step_add(
                            target,
                            WorkflowStepKind::AgentPrompt,
                            WorkflowSessionMode::New,
                            cx,
                        );
                    }))
                }),
            )
            .child(
                workflow_action_button(
                    "wf-step-add-script",
                    "+ Script",
                    0x0c4a6e,
                    0x075985,
                    0xe0f2fe,
                    add_disabled,
                    p,
                )
                .when(!add_disabled, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.reload_scripts_from_store();
                        this.handle_wf_step_add(
                            target,
                            WorkflowStepKind::RunScript,
                            WorkflowSessionMode::Continue,
                            cx,
                        );
                    }))
                }),
            )
            .child(
                workflow_action_button(
                    "wf-step-add-cp",
                    "+ Checkpoint",
                    0x78350f,
                    0x92400e,
                    0xfef3c7,
                    add_disabled,
                    p,
                )
                .when(!add_disabled, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_wf_step_add(
                            target,
                            WorkflowStepKind::Checkpoint,
                            WorkflowSessionMode::Continue,
                            cx,
                        );
                    }))
                }),
            );

        if show_task_status_option {
            add_bar = add_bar.child(
                workflow_action_button(
                    "wf-step-add-task",
                    "+ Update Task",
                    0x27272a,
                    0x3f3f46,
                    0xe4e4e7,
                    add_disabled,
                    p,
                )
                .when(!add_disabled, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_wf_step_add(
                            target,
                            WorkflowStepKind::UpdateTaskStatus,
                            WorkflowSessionMode::Continue,
                            cx,
                        );
                    }))
                }),
            );
        }

        div()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_secondary)
                    .child(if target == WorkflowStepEditorTarget::AutomationFollowUp {
                        format!(
                            "Bước tùy chỉnh tiếp nối ({}/{})",
                            steps.len(),
                            MAX_AUTOMATION_FOLLOW_UP_STEPS
                        )
                    } else {
                        format!("Danh sách bước ({})", steps.len())
                    }),
            )
            .child(step_list)
            .child(add_bar)
    }

    /// `@` mention popup for the shared step prompt input — mirrors the main
    /// composer popup but reads `step_attachment_ui.mention_popup`.
    fn render_wf_step_mention_popup(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let popup = &self.state.workflows.step_attachment_ui.mention_popup;
        if !popup.should_capture_keys() {
            return None;
        }
        let query = popup.query.as_ref()?;
        let mut box_el = div()
            .id("wf-step-at-mention-popup")
            .w_full()
            .max_h(px(220.0))
            .overflow_y_scroll()
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_raised)
            .flex()
            .flex_col();
        if popup.loading {
            box_el = box_el.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Đang tải tệp…"),
            );
        } else if let Some(err) = &popup.error {
            box_el = box_el.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xf87171, p))
                    .child(err.clone()),
            );
        } else if popup.items.is_empty() {
            box_el = box_el.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(format!("Không có tệp phù hợp với \"@{}\"", query.query)),
            );
        } else {
            for (ix, entry) in popup.items.iter().enumerate() {
                let selected = ix == popup.selected_index;
                let name = entry.name.clone();
                let rel_path = entry.rel_path.clone();
                box_el = box_el.child(
                    div()
                        .id(SharedString::from(format!("wf-step-at-mention-item-{ix}")))
                        .px(px(10.0))
                        .py(px(5.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .bg(if selected {
                            crate::theme::status_tint_for_hex(0x2563eb, 0.200, p)
                        } else {
                            p.bg_raised
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.state
                                .workflows
                                .step_attachment_ui
                                .mention_popup
                                .selected_index = ix;
                            this.handle_wf_step_mention_confirm(window, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_xs()
                                .text_color(if selected {
                                    crate::theme::status_ink_for_hex(0xbfdbfe, p)
                                } else {
                                    p.text_secondary
                                })
                                .child(name),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(260.0))
                                .truncate()
                                .text_xs()
                                .text_color(p.text_muted)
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
                        .text_color(p.text_muted)
                        .child("Kết quả bị cắt bớt — gõ thêm để lọc."),
                );
            }
        }
        Some(box_el)
    }

    /// Attachment controls + chips strip for the active step editor, rendered
    /// per [`WorkflowStepAttachmentMode`] (spec §4.2.3).
    fn render_wf_step_attachment_section(
        &self,
        target: WorkflowStepEditorTarget,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let mode = target.attachment_mode();
        if mode == WorkflowStepAttachmentMode::None {
            return None;
        }
        let (steps, active_idx, _) = self.wf_step_editor_steps(target);
        let step = steps.get(active_idx)?;
        if step.kind != WorkflowStepKind::AgentPrompt {
            return None;
        }
        let attachments = step.attachments.clone();
        let workspace = self.wf_step_effective_workspace(target, active_idx);
        let busy = self.wf_step_editor_submitting(target);
        let uploading = self.state.workflows.step_attachment_ui.uploading_count;
        let error = self.state.workflows.step_attachment_ui.error.clone();
        let notice = self.state.workflows.step_attachment_ui.notice.clone();

        let mut section = div().flex().flex_col().gap(px(6.0)).pt(px(2.0));

        // Action buttons row.
        let mut buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(div().text_xs().text_color(p.text_muted).child("Đính kèm:"));
        if mode == WorkflowStepAttachmentMode::Full {
            let file_disabled = busy;
            let image_disabled = busy;
            buttons = buttons
                .child(
                    workflow_action_button(
                        "wf-step-attach-file",
                        "+ Tệp",
                        0x1e3a8a,
                        0x1d4ed8,
                        0xdbeafe,
                        file_disabled,
                        p,
                    )
                    .when(!file_disabled, |btn| {
                        btn.on_click(cx.listener(|this, _event, window, cx| {
                            this.handle_wf_step_pick_files(window, cx);
                        }))
                    }),
                )
                .child(
                    workflow_action_button(
                        "wf-step-attach-image",
                        "📷 Ảnh",
                        0x1e3a8a,
                        0x1d4ed8,
                        0xdbeafe,
                        image_disabled,
                        p,
                    )
                    .when(!image_disabled, |btn| {
                        btn.on_click(cx.listener(|this, _event, window, cx| {
                            this.handle_wf_step_pick_files(window, cx);
                        }))
                    }),
                );
        }
        let at_disabled = busy || workspace.is_none();
        buttons = buttons.child(
            workflow_action_button(
                "wf-step-attach-at",
                "@ Tệp",
                0x14532d,
                0x166534,
                0xbbf7d0,
                at_disabled,
                p,
            )
            .when(!at_disabled, |btn| {
                btn.on_click(cx.listener(|this, _event, window, cx| {
                    this.handle_wf_step_insert_at_trigger(window, cx);
                }))
            }),
        );
        if mode == WorkflowStepAttachmentMode::WorkspaceOnly && workspace.is_none() {
            buttons = buttons.child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Chọn project để gợi ý @ tệp"),
            );
        }
        section = section.child(buttons);

        if uploading > 0 {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(format!("Đang tải lên… ({uploading})")),
            );
        }
        if let Some(err) = error {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err),
            );
        }
        if let Some(note) = notice {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfbbf24, p))
                    .child(note),
            );
        }

        if !attachments.is_empty() {
            let mut chips = div().flex().flex_wrap().items_center().gap(px(6.0));
            for (att_idx, att) in attachments.iter().enumerate() {
                chips = chips.child(self.render_wf_step_attachment_chip(
                    (target, active_idx),
                    att_idx,
                    att,
                    workspace.as_deref(),
                    busy,
                    cx,
                ));
            }
            section = section.child(chips);
        }

        Some(section)
    }

    /// One step-attachment chip: 48×48 image thumbnail (opens the independent
    /// lightbox) or a file chip, plus name/size and a `✕` remove button —
    /// same visual language as the composer `AttachmentStrip`.
    fn render_wf_step_attachment_chip(
        &self,
        editor: (WorkflowStepEditorTarget, usize),
        att_idx: usize,
        att: &PromptAttachment,
        workspace_path: Option<&str>,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let (target, step_idx) = editor;
        let name = attachment_display_name(att).to_string();
        let size_label = format_attachment_size(att.size_bytes);
        let thumb_path = if att.is_image {
            self.local_image_path_for(att, workspace_path)
        } else {
            None
        };

        let thumb: AnyElement = if let Some(path) = thumb_path {
            let lightbox_path = path.clone();
            let lightbox_name = name.clone();
            div()
                .id(SharedString::from(format!("wf-step-att-thumb-{att_idx}")))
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
                .border_color(p.border_strong)
                .bg(p.bg_raised)
                .flex()
                .items_center()
                .justify_center()
                .text_color(p.text_muted)
                .text_size(px(18.0))
                .child(if att.is_image { "🖼" } else { "📄" })
                .into_any_element()
        };

        let mut name_col = div().flex_1().min_w(px(0.0)).flex().flex_col().gap(px(1.0));
        name_col = name_col.child(
            div()
                .truncate()
                .text_xs()
                .text_color(p.text_secondary)
                .child(name),
        );
        if !size_label.is_empty() {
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
            .border_color(p.border_strong)
            .bg(p.bg_raised)
            .child(thumb)
            .child(name_col)
            .child(
                div()
                    .id(SharedString::from(format!("wf-step-att-remove-{att_idx}")))
                    .flex_shrink_0()
                    .w(px(20.0))
                    .h(px(20.0))
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(if busy { p.text_muted } else { p.text_secondary })
                    .when(!busy, |el| {
                        el.hover(|style| style.bg(p.bg_hover).text_color(p.text_primary))
                            .cursor_pointer()
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.handle_wf_step_remove_attachment(target, step_idx, att_idx, cx);
                    }))
                    .child("×"),
            )
            .into_any_element()
    }

    fn session_exists_in_state(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        !sid.is_empty()
            && (self
                .state
                .snapshot
                .sessions
                .iter()
                .any(|sess| sess.id == sid)
                || self.state.synthetic_sessions.contains_key(sid))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use agent_desk_core::models::{AgentType, Project, Session, SessionStatus, WorkspaceSnapshot};
    use agent_desk_core::workflow::{
        WorkflowError, WorkflowRetrySessionMode, WorkflowRun, WorkflowRunStatus, WorkflowStepKind,
        WorkflowStepRun, WorkflowStepSpec, WorkflowStepStatus,
    };

    use crate::state::{ActiveModal, ChatViewMode, WorkspaceState};
    use crate::workflow_state::WorkflowUiState;

    #[test]
    fn offline_server_handle_none_marks_workflows_unavailable_without_panic() {
        let mut ui = WorkflowUiState::default();
        super::apply_workflow_engine_availability(&mut ui, false);
        assert!(ui.offline_unavailable);
        assert_eq!(
            super::workflow_offline_banner_text(),
            "Máy chủ nội bộ chưa khởi động — Workflows tạm thời không khả dụng"
        );

        super::apply_workflow_engine_availability(&mut ui, true);
        assert!(!ui.offline_unavailable);
    }

    #[test]
    fn workflow_view_formats_errors_colors_and_anti_race_guards() {
        assert!(
            super::format_workflow_error(&WorkflowError::Conflict {
                code: "session_has_queue",
                message: "queued".into(),
            })
            .contains("hàng chờ")
        );
        assert!(
            super::format_workflow_error(&WorkflowError::Conflict {
                code: "session_in_workflow",
                message: "in wf".into(),
            })
            .contains("workflow")
        );
        assert!(
            super::format_workflow_error(&WorkflowError::Conflict {
                code: "session_locked_by_workflow",
                message: "locked".into(),
            })
            .contains("Tạm dừng")
        );
        assert_ne!(
            super::workflow_run_status_color(WorkflowRunStatus::Running),
            super::workflow_run_status_color(WorkflowRunStatus::WaitingCheckpoint)
        );
        assert_ne!(
            super::workflow_step_status_color(WorkflowStepStatus::Completed),
            super::workflow_step_status_color(WorkflowStepStatus::Failed)
        );

        assert!(super::should_retain_queued_prompt_on_workflow_guard(
            false,
            Some(true)
        ));
        assert!(super::should_retain_queued_prompt_on_workflow_guard(
            true,
            Some(false)
        ));
        assert!(!super::should_retain_queued_prompt_on_workflow_guard(
            false,
            Some(false)
        ));
        assert!(!super::should_retain_queued_prompt_on_workflow_guard(
            false, None
        ));

        assert_eq!(
            super::session_mutation_workflow_error_code(false, Some(true), false),
            Some("session_in_workflow")
        );
        assert_eq!(
            super::session_mutation_workflow_error_code(false, Some(false), true),
            Some("session_active")
        );
        assert_eq!(
            super::session_mutation_workflow_error_code(false, Some(false), false),
            None
        );

        let snap = WorkspaceSnapshot {
            projects: vec![Project {
                id: "p1".into(),
                name: "proj-a".into(),
                path: "/tmp/proj-a/".into(),
                ..Default::default()
            }],
            sessions: vec![
                Session {
                    id: "s1".into(),
                    project_name: "proj-a".into(),
                    workspace_path: "/tmp/proj-a".into(),
                    agent_type: AgentType::Antigravity,
                    status: SessionStatus::Idle,
                    ..Default::default()
                },
                Session {
                    id: "s2".into(),
                    project_name: "proj-b".into(),
                    workspace_path: "/tmp/proj-b".into(),
                    agent_type: AgentType::Antigravity,
                    status: SessionStatus::Running,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let options = super::collect_workflow_project_options(&snap, &HashMap::new());
        assert_eq!(options.len(), 2);

        let ws_state = WorkspaceState::new(snap);
        let attachable =
            super::collect_workflow_attachable_sessions(&ws_state, Some("/tmp/proj-b"), None);
        assert_eq!(attachable[0].id, "s2");
    }

    #[test]
    fn workflow_progress_label_and_checkpoint_retry_target_resolution() {
        let mut run = WorkflowRun {
            id: "wfr-1".into(),
            status: WorkflowRunStatus::Running,
            waiting_current_turn: true,
            current_step_index: -1,
            steps: vec![
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "s0".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "step 1".into(),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "s1".into(),
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            super::workflow_run_step_progress_label(&run),
            "Waiting for current turn (2 steps)"
        );

        run.waiting_current_turn = false;
        run.current_step_index = 1;
        assert_eq!(super::workflow_run_step_progress_label(&run), "Step 2/2");

        run.status = WorkflowRunStatus::Completed;
        assert_eq!(
            super::workflow_run_step_progress_label(&run),
            "Completed 2/2"
        );
        assert_eq!(
            super::workflow_strip_status_label(WorkflowRunStatus::WaitingCheckpoint),
            "Waiting Approval"
        );
        assert_eq!(
            super::workflow_checkpoint_step_title(&run.steps[1].spec, 1),
            "Step 2: Checkpoint"
        );

        let targets = vec![(0, "Step 1".into()), (2, "Step 3".into())];
        assert_eq!(
            super::effective_checkpoint_retry_target(None, &targets),
            Some(2)
        );
        assert_eq!(
            super::effective_checkpoint_retry_target(Some(0), &targets),
            Some(0)
        );
        assert_eq!(
            super::effective_checkpoint_retry_target(Some(99), &targets),
            Some(2)
        );
        assert_eq!(
            super::workflow_step_toggle_key("wfr-1", "", 1),
            "wfr-1:idx-1"
        );
        assert_eq!(
            super::workflow_step_toggle_key("wfr-1", "wfs-9", 1),
            "wfr-1:wfs-9"
        );
        let _ = WorkflowRetrySessionMode::Reuse;
    }

    #[test]
    fn workflow_error_refresh_and_chat_banner_helpers() {
        assert!(super::should_refresh_workflows_on_error(
            &WorkflowError::InvalidTransition {
                code: "invalid_transition",
                message: "stale".into(),
            }
        ));
        assert!(super::should_refresh_workflows_on_error(
            &WorkflowError::Conflict {
                code: "session_in_workflow",
                message: "conflict".into(),
            }
        ));
        assert!(!super::should_refresh_workflows_on_error(
            &WorkflowError::NotFound {
                code: "workflow_run_not_found",
                message: "missing".into(),
            }
        ));
        assert!(!super::should_refresh_workflows_on_error(
            &WorkflowError::RunnerUnavailable("down".into())
        ));

        assert!(super::should_apply_workflow_refresh(3, 3));
        assert!(!super::should_apply_workflow_refresh(2, 3));
        assert_eq!(
            super::resolve_background_workflow_reload(false, 2, 3),
            super::BackgroundWorkflowReloadResolution::MarkOffline
        );
        assert_eq!(
            super::resolve_background_workflow_reload(true, 3, 3),
            super::BackgroundWorkflowReloadResolution::ApplyResult
        );
        assert_eq!(
            super::resolve_background_workflow_reload(true, 2, 3),
            super::BackgroundWorkflowReloadResolution::RefetchFromEngine
        );

        assert_eq!(
            super::workflow_action_error_for_status_banner(
                &ChatViewMode::Chat,
                &ActiveModal::None,
                Some("err"),
            ),
            Some("err")
        );
        assert_eq!(
            super::workflow_action_error_for_status_banner(
                &ChatViewMode::Diff,
                &ActiveModal::None,
                Some("err"),
            ),
            Some("err")
        );
        assert_eq!(
            super::workflow_action_error_for_status_banner(
                &ChatViewMode::Subagent {
                    parent_session_id: "p1".into(),
                    subagent_id: "s1".into(),
                },
                &ActiveModal::None,
                Some("err"),
            ),
            None
        );
        assert_eq!(
            super::workflow_action_error_for_status_banner(
                &ChatViewMode::Workflows,
                &ActiveModal::None,
                Some("err"),
            ),
            None
        );
        assert_eq!(
            super::workflow_action_error_for_status_banner(
                &ChatViewMode::Chat,
                &ActiveModal::WorkflowRunLauncher {
                    template_id: None,
                    attach_session_id: None,
                },
                Some("err"),
            ),
            None
        );

        assert!(super::should_close_workflow_modal_on_submit(
            &ActiveModal::WorkflowTemplateEditor { template_id: None },
            true,
        ));
        assert!(!super::should_close_workflow_modal_on_submit(
            &ActiveModal::WorkflowRunLauncher {
                template_id: None,
                attach_session_id: None,
            },
            true,
        ));
        assert!(!super::should_close_workflow_modal_on_submit(
            &ActiveModal::None,
            false,
        ));
        assert!(super::should_close_workflow_modal_on_submit(
            &ActiveModal::WorkflowRunLauncher {
                template_id: None,
                attach_session_id: None,
            },
            false,
        ));
    }

    #[test]
    fn workflow_run_detail_actions_deduplicate_paused_pending_resume_and_retry() {
        let mut run = WorkflowRun {
            id: "wfr-actions".into(),
            status: WorkflowRunStatus::Paused,
            current_step_index: 0,
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "s0".into(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "do work".into(),
                    ..Default::default()
                },
                status: WorkflowStepStatus::Pending,
                ..Default::default()
            }],
            ..Default::default()
        };

        let paused_pending =
            super::WorkflowRunDetailActions::for_run(&run).expect("paused run has actions");
        assert!(!paused_pending.can_direct_resume);
        assert!(paused_pending.can_retry_modes);
        assert!(paused_pending.can_skip);

        run.steps[0].status = WorkflowStepStatus::Running;
        let paused_running = super::WorkflowRunDetailActions::for_run(&run)
            .expect("paused running step has actions");
        assert!(paused_running.can_direct_resume);
        assert!(!paused_running.can_retry_modes);
        assert!(!paused_running.can_skip);

        run.steps[0].status = WorkflowStepStatus::Pending;
        run.waiting_current_turn = true;
        let paused_waiting_turn = super::WorkflowRunDetailActions::for_run(&run)
            .expect("paused waiting turn has actions");
        assert!(paused_waiting_turn.can_direct_resume);
        assert!(!paused_waiting_turn.can_retry_modes);
        assert!(!paused_waiting_turn.can_skip);

        run.waiting_current_turn = false;
        run.steps[0].spec.kind = WorkflowStepKind::UpdateTaskStatus;
        let paused_task_step =
            super::WorkflowRunDetailActions::for_run(&run).expect("paused task step has actions");
        assert!(paused_task_step.can_direct_resume);
        assert!(!paused_task_step.can_retry_modes);
        assert!(paused_task_step.can_skip);

        run.status = WorkflowRunStatus::Failed;
        run.steps[0].spec.kind = WorkflowStepKind::AgentPrompt;
        run.steps[0].status = WorkflowStepStatus::Failed;
        let failed_agent =
            super::WorkflowRunDetailActions::for_run(&run).expect("failed step has actions");
        assert!(!failed_agent.can_direct_resume);
        assert!(failed_agent.can_retry_modes);
        assert!(failed_agent.can_skip);

        run.status = WorkflowRunStatus::Paused;
        run.steps[0].status = WorkflowStepStatus::Completed;
        let paused_completed_step = super::WorkflowRunDetailActions::for_run(&run)
            .expect("paused completed step has actions");
        assert!(paused_completed_step.can_direct_resume);
        assert!(!paused_completed_step.can_retry_modes);
        assert!(!paused_completed_step.can_skip);

        run.steps[0].status = WorkflowStepStatus::Skipped;
        let paused_skipped_step = super::WorkflowRunDetailActions::for_run(&run)
            .expect("paused skipped step has actions");
        assert!(paused_skipped_step.can_direct_resume);
        assert!(!paused_skipped_step.can_retry_modes);
        assert!(!paused_skipped_step.can_skip);

        run.status = WorkflowRunStatus::Running;
        assert!(super::WorkflowRunDetailActions::for_run(&run).is_none());
    }

    #[test]
    fn attach_step_editor_enables_existing_mode_while_template_hides_it() {
        use agent_desk_core::workflow::WorkflowSessionMode;

        let tpl_modes =
            super::allowed_session_modes_for_step_editor(super::WorkflowStepEditorTarget::Template);
        assert!(!tpl_modes.contains(&WorkflowSessionMode::Existing));
        assert_eq!(
            tpl_modes,
            &[
                WorkflowSessionMode::Continue,
                WorkflowSessionMode::New,
                WorkflowSessionMode::NewSub,
            ]
        );

        let custom_modes = super::allowed_session_modes_for_step_editor(
            super::WorkflowStepEditorTarget::CustomRun,
        );
        assert!(!custom_modes.contains(&WorkflowSessionMode::Existing));

        let attach_modes =
            super::allowed_session_modes_for_step_editor(super::WorkflowStepEditorTarget::Attach);
        assert!(attach_modes.contains(&WorkflowSessionMode::Existing));
        assert_eq!(
            attach_modes,
            &[
                WorkflowSessionMode::Continue,
                WorkflowSessionMode::New,
                WorkflowSessionMode::NewSub,
                WorkflowSessionMode::Existing,
            ]
        );

        let run_editor_modes = super::allowed_session_modes_for_step_editor(
            super::WorkflowStepEditorTarget::RunEditor,
        );
        assert!(run_editor_modes.contains(&WorkflowSessionMode::Existing));
        assert_eq!(
            run_editor_modes,
            &[
                WorkflowSessionMode::Continue,
                WorkflowSessionMode::New,
                WorkflowSessionMode::NewSub,
                WorkflowSessionMode::Existing,
            ]
        );

        let aut_modes = super::allowed_session_modes_for_step_editor(
            super::WorkflowStepEditorTarget::AutomationFollowUp,
        );
        assert!(aut_modes.contains(&WorkflowSessionMode::Existing));
    }

    #[test]
    fn run_editor_save_blocking_executes_steps_before_project_and_aborts_on_steps_error() {
        use std::sync::{Arc, Mutex};

        use agent_desk_core::models::SessionStatus;
        use agent_desk_core::settings_store::SettingsStore;
        use agent_desk_core::workflow::{
            StartRunInput, UpdateRunProjectInput, WorkflowEngine, WorkflowEngineConfig,
            WorkflowSessionMode, WorkflowSessionRef, WorkflowSessionRunner, WorkflowStepKind,
        };
        use agent_desk_core::workspace::WorkspacePaths;

        use crate::workflow_state::{WorkflowRunStepsEditorDraft, run_editor_save_plan};

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TempDir(std::env::temp_dir().join(format!(
            "agent-desk-run-editor-save-{}-{}",
            std::process::id(),
            crate::view::now_epoch_ms()
        )));
        let ws_a = dir.0.join("proj-a");
        let ws_b = dir.0.join("proj-b");
        std::fs::create_dir_all(&ws_a).expect("ws_a");
        std::fs::create_dir_all(&ws_b).expect("ws_b");
        let ws_a_str = ws_a.to_string_lossy().to_string();
        let ws_b_str = ws_b.to_string_lossy().to_string();

        struct MockRunner {
            ws_a: String,
            ws_b: String,
            validated_paths: Mutex<Vec<String>>,
        }
        impl WorkflowSessionRunner for MockRunner {
            fn validate_workspace_path(
                &self,
                raw_path: &str,
            ) -> Result<(String, String), WorkflowError> {
                let clean = raw_path.trim().to_string();
                self.validated_paths
                    .lock()
                    .expect("lock")
                    .push(clean.clone());
                if clean == self.ws_a {
                    Ok((clean, "proj-a".into()))
                } else if clean == self.ws_b {
                    Ok((clean, "proj-b".into()))
                } else {
                    Err(WorkflowError::InvalidInput {
                        code: "invalid_workspace",
                        message: format!("Invalid workspace: {clean}"),
                    })
                }
            }

            fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
                match session_id {
                    "sess-busy" => Some(WorkflowSessionRef {
                        id: session_id.to_string(),
                        workspace_path: self.ws_a.clone(),
                        project_name: "proj-a".into(),
                        title: "Session".into(),
                        agent_type: AgentType::Antigravity,
                        status: SessionStatus::Running,
                        is_local_busy: true,
                        ..Default::default()
                    }),
                    "sess-external" => Some(WorkflowSessionRef {
                        id: session_id.to_string(),
                        workspace_path: self.ws_a.clone(),
                        project_name: "proj-a".into(),
                        title: "External Session".into(),
                        agent_type: AgentType::Antigravity,
                        status: SessionStatus::Running,
                        is_local_busy: false,
                        is_external_busy: true,
                        ..Default::default()
                    }),
                    _ => None,
                }
            }

            fn is_session_busy(&self, _session_id: &str) -> bool {
                true
            }

            fn extract_session_output(&self, _session_id: &str) -> String {
                String::new()
            }

            fn start_new_session(
                &self,
                _params: agent_desk_core::workflow::WorkflowStartSessionParams,
            ) -> Result<String, WorkflowError> {
                Ok("sess-new".into())
            }

            fn send_prompt(
                &self,
                _params: agent_desk_core::workflow::WorkflowSendPromptParams,
            ) -> Result<(), WorkflowError> {
                Ok(())
            }

            fn stop_session(&self, _session_id: &str) -> bool {
                false
            }
        }

        let store = Arc::new(SettingsStore::open(dir.0.join("state.db")).expect("state db"));
        let runner = Arc::new(MockRunner {
            ws_a: ws_a_str.clone(),
            ws_b: ws_b_str.clone(),
            validated_paths: Mutex::new(Vec::new()),
        });
        let engine = WorkflowEngine::new(WorkflowEngineConfig {
            paths: WorkspacePaths::from_home(&dir.0),
            settings_store: Some(store),
            runner: Some(runner.clone()),
            notifier: None,
            node_id: "local".into(),
        });

        let started = engine
            .start_run(
                StartRunInput {
                    name: "Live Edit".into(),
                    workspace_path: ws_a_str.clone(),
                    project_name: "proj-a".into(),
                    attach_session_id: "sess-busy".into(),
                    default_agent: Some(AgentType::Antigravity),
                    steps: vec![WorkflowStepSpec {
                        id: "st-1".into(),
                        title: "Initial".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Do initial".into(),
                        session_mode: Some(WorkflowSessionMode::Continue),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                1_700_000_000_000,
            )
            .expect("start_run");
        assert!(started.waiting_current_turn);
        runner.validated_paths.lock().expect("lock").clear();

        // 1. If update_run_steps fails (e.g., Existing target session busy in external IDE),
        //    update_run_project MUST NOT execute and workspace_path stays ws_a_str.
        let mut bad_steps_draft =
            WorkflowRunStepsEditorDraft::from_run(&started).expect("editable run");
        bad_steps_draft.set_workspace(ws_b_str.clone(), "proj-b".into());
        assert!(bad_steps_draft.set_step_mode(0, WorkflowSessionMode::Existing));
        assert!(bad_steps_draft.set_target_session(0, "sess-external"));
        let bad_steps = bad_steps_draft.build_steps().expect("draft builds");
        let plan = run_editor_save_plan(bad_steps_draft.is_workspace_dirty(&started));
        let fail_steps = super::execute_run_editor_save_blocking(
            &engine,
            &started.id,
            bad_steps,
            &plan,
            Some(UpdateRunProjectInput {
                workspace_path: ws_b_str.clone(),
                project_name: "proj-b".into(),
                node_id: started.node_id.clone(),
            }),
            1_700_000_001_000,
        );
        assert!(matches!(
            fail_steps,
            super::RunEditorSaveOutcome::StepsFailed { .. }
        ));
        assert!(
            runner.validated_paths.lock().expect("lock").is_empty(),
            "update_run_project must not run when update_run_steps fails"
        );
        let after_fail_steps = engine.get_run(&started.id).expect("get_run");
        assert_eq!(after_fail_steps.workspace_path, ws_a_str);

        // 2. When update_run_steps succeeds and update_run_project fails, steps ARE persisted in
        //    saved_run while workspace_path stays ws_a_str so user can retry project.
        let mut bad_proj_draft =
            WorkflowRunStepsEditorDraft::from_run(&after_fail_steps).expect("editable run");
        bad_proj_draft.steps[0].prompt = "Updated step prompt".into();
        bad_proj_draft.add_step(WorkflowStepKind::Checkpoint);
        bad_proj_draft.set_workspace("/tmp/does-not-exist-4c2".into(), "bad".into());
        let valid_steps = bad_proj_draft.build_steps().expect("valid steps");
        let plan = run_editor_save_plan(bad_proj_draft.is_workspace_dirty(&after_fail_steps));
        let fail_proj = super::execute_run_editor_save_blocking(
            &engine,
            &started.id,
            valid_steps,
            &plan,
            Some(UpdateRunProjectInput {
                workspace_path: "/tmp/does-not-exist-4c2".into(),
                project_name: "bad".into(),
                node_id: started.node_id.clone(),
            }),
            1_700_000_002_000,
        );
        let saved_run = match fail_proj {
            super::RunEditorSaveOutcome::ProjectFailedAfterStepsSaved {
                error,
                saved_run: Some(run),
                runs: Some(runs),
                ..
            } => {
                assert_eq!(error.code(), Some("invalid_workspace"));
                assert!(!runs.is_empty());
                *run
            }
            other => panic!("expected ProjectFailedAfterStepsSaved, got {other:?}"),
        };
        assert_eq!(saved_run.steps.len(), 2);
        assert_eq!(saved_run.steps[0].spec.prompt, "Updated step prompt");
        assert_eq!(saved_run.steps[1].spec.kind, WorkflowStepKind::Checkpoint);
        assert_eq!(saved_run.workspace_path, ws_a_str);

        // 3. Retry with valid workspace saves both steps and project cleanly.
        bad_proj_draft.sync_steps_from_saved_run(&saved_run);
        bad_proj_draft.set_workspace(ws_b_str.clone(), "proj-b".into());
        let retry_steps = bad_proj_draft.build_steps().expect("retry steps");
        let plan = run_editor_save_plan(bad_proj_draft.is_workspace_dirty(&saved_run));
        let saved = super::execute_run_editor_save_blocking(
            &engine,
            &started.id,
            retry_steps,
            &plan,
            Some(UpdateRunProjectInput {
                workspace_path: ws_b_str.clone(),
                project_name: "proj-b".into(),
                node_id: started.node_id.clone(),
            }),
            1_700_000_003_000,
        );
        assert!(matches!(saved, super::RunEditorSaveOutcome::Saved { .. }));
        let final_run = engine.get_run(&started.id).expect("get final run");
        assert_eq!(final_run.workspace_path, ws_b_str);
        assert_eq!(final_run.project_name, "proj-b");
        assert_eq!(final_run.steps.len(), 2);
        assert_eq!(final_run.steps[0].spec.prompt, "Updated step prompt");
    }

    #[test]
    fn workflow_attach_trigger_disable_and_workspace_filter_respect_session_and_draft() {
        let s1 = Session {
            id: "s1".into(),
            title: "Session 1".into(),
            agent_type: AgentType::Antigravity,
            workspace_path: "/tmp/proj-a".into(),
            project_name: "proj-a".into(),
            status: SessionStatus::Idle,
            ..Default::default()
        };
        let s_non_agy = Session {
            id: "s2".into(),
            title: "Other".into(),
            agent_type: AgentType::Other("unknown".into()),
            workspace_path: "/tmp/proj-b".into(),
            project_name: "proj-b".into(),
            status: SessionStatus::Idle,
            ..Default::default()
        };
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![
                Project {
                    id: "pa".into(),
                    name: "proj-a".into(),
                    path: "/tmp/proj-a".into(),
                    ..Default::default()
                },
                Project {
                    id: "pb".into(),
                    name: "proj-b".into(),
                    path: "/tmp/proj-b".into(),
                    ..Default::default()
                },
            ],
            sessions: vec![s1, s_non_agy],
            ..WorkspaceSnapshot::default()
        });

        state.select_session("s1".into());
        assert!(!super::is_workflow_attach_disabled(&state));
        assert_eq!(
            super::active_attach_workspace_filter(&state),
            Some("/tmp/proj-a")
        );

        // Offline disables attach trigger.
        state.workflows.set_offline_unavailable(true);
        assert!(super::is_workflow_attach_disabled(&state));
        state.workflows.set_offline_unavailable(false);

        // Active workflow on selected session disables attach trigger.
        state.replace_workflows(
            Vec::new(),
            vec![WorkflowRun {
                id: "wfr-active".into(),
                status: WorkflowRunStatus::Running,
                attached_session_id: "s1".into(),
                ..Default::default()
            }],
        );
        assert!(super::is_workflow_attach_disabled(&state));

        // New session draft ignores the previously selected session's active workflow and uses
        // the draft's workspace path as filter.
        state.select_project(Some("proj-b".into()));
        assert!(state.begin_new_session_draft().is_ok());
        assert!(!super::is_workflow_attach_disabled(&state));
        assert_eq!(
            super::active_attach_workspace_filter(&state),
            Some("/tmp/proj-b")
        );

        // Non-Antigravity session disables Composer and attach trigger.
        state.cancel_new_session_draft();
        state.select_session("s2".into());
        assert!(super::is_workflow_attach_disabled(&state));
    }

    #[test]
    fn collect_workflow_attachable_sessions_excludes_current_session_for_composer_attach() {
        use crate::workflow_state::WorkflowAttachDraft;
        use agent_desk_core::models::WorkspaceSnapshot;
        use agent_desk_core::workflow::{WorkflowRun, WorkflowRunStatus};

        let s_current = Session {
            id: "s-current".into(),
            title: "Current Idle".into(),
            agent_type: AgentType::Antigravity,
            workspace_path: "/tmp/proj-a".into(),
            project_name: "proj-a".into(),
            status: SessionStatus::Idle,
            updated_at_ms: 9_999,
            ..Default::default()
        };
        let s_other = Session {
            id: "s-other".into(),
            title: "Other Idle".into(),
            agent_type: AgentType::Antigravity,
            workspace_path: "/tmp/proj-a".into(),
            project_name: "proj-a".into(),
            status: SessionStatus::Idle,
            updated_at_ms: 500,
            ..Default::default()
        };
        let s_busy = Session {
            id: "s-busy".into(),
            title: "Busy External".into(),
            agent_type: AgentType::Antigravity,
            workspace_path: "/tmp/proj-a".into(),
            project_name: "proj-a".into(),
            status: SessionStatus::Running,
            updated_at_ms: 8_000,
            ..Default::default()
        };

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "pa".into(),
                name: "proj-a".into(),
                path: "/tmp/proj-a".into(),
                ..Default::default()
            }],
            sessions: vec![s_current.clone(), s_other, s_busy.clone()],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("s-current".into());
        assert_eq!(
            super::composer_attach_exclude_session_id(&state),
            Some("s-current")
        );

        let composer_opts = super::collect_workflow_attachable_sessions(
            &state,
            Some("/tmp/proj-a"),
            super::composer_attach_exclude_session_id(&state),
        );
        assert_eq!(
            composer_opts
                .iter()
                .map(|opt| opt.id.as_str())
                .collect::<Vec<_>>(),
            vec!["s-other", "s-busy"]
        );
        let handoff = composer_opts
            .iter()
            .find(|opt| opt.disabled_reason.is_none());
        assert_eq!(handoff.map(|opt| opt.id.as_str()), Some("s-other"));

        // RunEditor (exclude = None) retains all Antigravity sessions.
        let run_editor_opts =
            super::collect_workflow_attachable_sessions(&state, Some("/tmp/proj-a"), None);
        assert_eq!(run_editor_opts[0].id, "s-current");

        // When only current session and an external running session exist, handoff_opt is None.
        let mut only_current_state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s_current, s_busy],
            ..WorkspaceSnapshot::default()
        });
        only_current_state.select_session("s-current".into());
        let no_handoff_opts = super::collect_workflow_attachable_sessions(
            &only_current_state,
            Some("/tmp/proj-a"),
            super::composer_attach_exclude_session_id(&only_current_state),
        );
        assert_eq!(no_handoff_opts.len(), 1);
        assert_eq!(no_handoff_opts[0].id, "s-busy");
        assert!(
            no_handoff_opts
                .iter()
                .all(|opt| opt.disabled_reason.is_some())
        );

        // In new_session_draft mode, no existing session is excluded.
        only_current_state.select_project(Some("proj-a".into()));
        let _ = only_current_state.begin_new_session_draft();
        assert_eq!(
            super::composer_attach_exclude_session_id(&only_current_state),
            None
        );

        // Stale attach clearing when selected non-draft session gains an active workflow.
        state
            .workflows
            .set_attach(Some(WorkflowAttachDraft::from_custom()));
        state.workflows.attach_popover_open = true;
        state.replace_workflows(
            Vec::new(),
            vec![WorkflowRun {
                id: "wfr-paused".into(),
                status: WorkflowRunStatus::Paused,
                attached_session_id: "s-current".into(),
                ..Default::default()
            }],
        );
        let (cleared, close_modal) =
            super::reconcile_composer_attach_on_workflow_refresh(&mut state);
        assert!(cleared);
        assert!(!close_modal);
        assert_eq!(state.workflows.attach, None);
        assert!(!state.workflows.attach_popover_open);
        assert!(super::is_workflow_attach_disabled(&state));

        // If WorkflowAttachEditor was open, reconciliation clears backup and requests modal close.
        state.replace_workflows(Vec::new(), Vec::new());
        assert!(
            state
                .workflows
                .begin_attach_editor(Some(WorkflowAttachDraft::from_custom()))
        );
        state.open_modal(ActiveModal::WorkflowAttachEditor);
        state.replace_workflows(
            Vec::new(),
            vec![WorkflowRun {
                id: "wfr-cp".into(),
                status: WorkflowRunStatus::WaitingCheckpoint,
                attached_session_id: "s-current".into(),
                ..Default::default()
            }],
        );
        let (cleared_modal, should_close) =
            super::reconcile_composer_attach_on_workflow_refresh(&mut state);
        assert!(cleared_modal);
        assert!(should_close);
        assert_eq!(state.workflows.attach, None);
        assert_eq!(state.workflows.attach_editor_backup, None);
        state.close_modal();
        assert_eq!(state.workflows.attach, None);
    }
}
