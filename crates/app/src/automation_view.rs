//! Desktop GPUI **Schedules** tab (Stage 4D-1 scheduled automations).
//!
//! Mirrors `workflow_view.rs`: pure state lives in [`crate::automation_state`],
//! this module only renders and wires `AgentDeskView` handlers. All engine calls
//! run on the background executor; the UI never blocks on SQLite.

use agent_desk_core::automation::{
    AutomationActionKind, AutomationError, AutomationJob, AutomationJobInput, AutomationJobPatch,
    AutomationRun, AutomationRunStatus, AutomationScheduleKind, AutomationSessionMode,
    MAX_AUTOMATION_FOLLOW_UP_TEMPLATES, MAX_AUTOMATION_RUN_ATS, MAX_AUTOMATION_RUNS_IN_STATE,
    MAX_AUTOMATION_SKIP_DATES, MAX_AUTOMATION_TIMES_OF_DAY, SystemLocalCalendar,
};
use agent_desk_core::models::AgentType;
use agent_desk_core::workflow::WorkflowTemplate;
use gpui::{
    Context, Div, ElementId, FontWeight, SharedString, Stateful, Window, div, prelude::*, px,
};

use crate::automation_state::{
    AUTOMATION_HISTORY_PREVIEW_LIMIT, AutomationEditorField, AutomationJobEditorState,
    apply_automation_engine_availability, automation_action_summary, automation_next_run_label,
    automation_run_status_label, automation_trigger_source_label,
    format_automation_schedule_summary, format_local_datetime_short,
};
use crate::state::{ActiveModal, ChatViewMode, project_name_from_path};
use crate::view::{
    AgentDeskView, empty_state_card, header_button, metadata_error_banner,
    normalize_project_path_for_compare, now_epoch_ms, truncate_chars,
};
use crate::workflow_state::{WorkflowStepEditorTarget, WorkflowTab};
use crate::workflow_view::{workflow_action_button, workflow_badge};

/// Offline notice shown when the embedded local server / `AutomationEngine` failed to start.
pub(crate) fn automation_offline_banner_text() -> &'static str {
    "Máy chủ nội bộ chưa khởi động — Lịch tự động tạm thời không khả dụng"
}

/// Formats an [`AutomationError`] into a concise Vietnamese user-facing message.
pub(crate) fn format_automation_error(err: &AutomationError) -> String {
    match err.code() {
        Some("automation_not_found") | Some("job_not_found") => {
            "Không tìm thấy lịch tự động (có thể đã bị xóa).".to_string()
        }
        Some(_) => err.to_string(),
        None => match err {
            AutomationError::RunnerUnavailable(msg) => {
                format!("Bộ lập lịch tạm thời chưa sẵn sàng: {msg}")
            }
            AutomationError::Storage(core_err) => {
                format!("Lỗi lưu trữ lịch tự động: {core_err}")
            }
            _ => err.to_string(),
        },
    }
}

fn run_status_badge_color(status: AutomationRunStatus) -> u32 {
    match status {
        AutomationRunStatus::Dispatching => 0x3b82f6,
        AutomationRunStatus::Triggered => 0x22c55e,
        AutomationRunStatus::Skipped => 0xf59e0b,
        AutomationRunStatus::Failed => 0xdc2626,
    }
}

fn schedule_kind_label(kind: AutomationScheduleKind) -> &'static str {
    match kind {
        AutomationScheduleKind::Once => "Một lần",
        AutomationScheduleKind::Daily => "Hàng ngày",
        AutomationScheduleKind::Weekly => "Hàng tuần",
        AutomationScheduleKind::Monthly => "Hàng tháng",
        AutomationScheduleKind::Interval => "Theo khoảng",
    }
}

/// Chip-style picker button for schedule/action/session/template selection.
fn automation_chip_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    picked: bool,
    p: &'static crate::theme::ThemeTokens,
) -> Stateful<Div> {
    header_button(id, label, picked, p)
}

const WEEKDAY_CHIP_LABELS: [&str; 7] = ["CN", "T2", "T3", "T4", "T5", "T6", "T7"];
const SCHEDULE_KINDS: [AutomationScheduleKind; 5] = [
    AutomationScheduleKind::Once,
    AutomationScheduleKind::Daily,
    AutomationScheduleKind::Weekly,
    AutomationScheduleKind::Monthly,
    AutomationScheduleKind::Interval,
];

/// Validated payload sent to the engine on editor submit.
enum AutomationEditorPayload {
    Create(AutomationJobInput),
    Update(String, AutomationJobPatch),
}

impl AgentDeskView {
    /// Refreshes automation jobs and recent runs from the shared `AutomationEngine`.
    pub(crate) fn refresh_automations_from_engine(&mut self, cx: &mut Context<Self>) {
        self.automation_refresh_generation = self.automation_refresh_generation.saturating_add(1);
        let generation = self.automation_refresh_generation;

        let Some(engine) = self.server_handle.as_ref().map(|h| h.automation_engine()) else {
            apply_automation_engine_availability(&mut self.state.automations, false);
            cx.notify();
            return;
        };

        apply_automation_engine_availability(&mut self.state.automations, true);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let jobs = engine.list_jobs()?;
                    let runs = engine.list_runs(None, Some(MAX_AUTOMATION_RUNS_IN_STATE))?;
                    Ok::<_, AutomationError>((jobs, runs))
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.automation_refresh_generation != generation {
                    return;
                }
                match result {
                    Ok((jobs, runs)) => {
                        view.apply_automation_snapshot(jobs, runs);
                    }
                    Err(err) => {
                        view.state.automations.error = Some(format_automation_error(&err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Applies a fresh `(jobs, runs)` snapshot fetched after a mutation or refresh.
    fn apply_automation_snapshot(&mut self, jobs: Vec<AutomationJob>, runs: Vec<AutomationRun>) {
        self.state.automations.jobs = jobs;
        self.state.automations.runs = runs;
        self.state.automations.error = None;
    }

    /// Opens the Create automation job modal pre-filled from a Workflow Template card shortcut.
    pub(crate) fn open_automation_job_editor_for_template(
        &mut self,
        template: WorkflowTemplate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.automations.engine_available {
            self.state.automations.error = Some(automation_offline_banner_text().to_string());
            cx.notify();
            return;
        }
        let now_ms = now_epoch_ms();
        let calendar = SystemLocalCalendar;
        let picker_projects = self.state.snapshot.projects.clone();
        let picker_templates = self.state.workflows.templates.clone();
        let draft = AutomationJobEditorState::new_from_template(
            &template,
            &picker_projects,
            &picker_templates,
            now_ms,
            &calendar,
        );
        self.open_automation_job_editor_with_draft(draft, window, cx);
    }

    /// Opens the Create/Edit automation job modal, wiring picker options and IME inputs.
    pub(crate) fn open_automation_job_editor(
        &mut self,
        job_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.automations.engine_available {
            self.state.automations.error = Some(automation_offline_banner_text().to_string());
            cx.notify();
            return;
        }
        let now_ms = now_epoch_ms();
        let calendar = SystemLocalCalendar;
        let picker_projects = self.state.snapshot.projects.clone();
        let picker_templates = self.state.workflows.templates.clone();

        let draft = match job_id.as_deref() {
            Some(id) => self
                .state
                .automations
                .jobs
                .iter()
                .find(|job| job.id == id)
                .map(|job| AutomationJobEditorState::from_existing(job, &calendar))
                .unwrap_or_else(|| {
                    AutomationJobEditorState::new_create(
                        &picker_projects,
                        &picker_templates,
                        now_ms,
                        &calendar,
                    )
                }),
            None => AutomationJobEditorState::new_create(
                &picker_projects,
                &picker_templates,
                now_ms,
                &calendar,
            ),
        };
        self.open_automation_job_editor_with_draft(draft, window, cx);
    }

    fn open_automation_job_editor_with_draft(
        &mut self,
        mut draft: AutomationJobEditorState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picker_projects = self.state.snapshot.projects.clone();
        let picker_templates = self.state.workflows.templates.clone();
        let picker_groups = self.state.snapshot.groups.clone();
        let picker_sessions: Vec<_> = self
            .state
            .snapshot
            .sessions
            .iter()
            .filter(|sess| sess.agent_type == AgentType::Antigravity && !sess.is_multi_agent)
            .cloned()
            .collect();
        draft.set_picker_options(
            &picker_projects,
            &picker_templates,
            &picker_groups,
            &picker_sessions,
        );
        self.capture_previous_focus(window, cx);
        self.state.automations.editor = Some(draft);
        self.state.open_modal(ActiveModal::AutomationJobEditor);
        self.sync_automation_editor_inputs(cx);
        self.wf_modal_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
        let focus_handle = self.aut_name_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    /// Pushes every editor draft field into its IME-safe `ComposerView` input.
    fn sync_automation_editor_inputs(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = self.state.automations.editor.as_ref() else {
            return;
        };
        let name = ed.name.clone();
        let once = ed.once_datetime_input.clone();
        let time = ed.time_of_day_input.clone();
        let days = ed.days_of_month_input.clone();
        let interval = ed.interval_minutes_input.clone();
        let skip_from = ed.skip_date_from_input.clone();
        let skip_to = ed.skip_date_to_input.clone();
        let prompt = ed.prompt.clone();
        let title = ed.input_title.clone();
        let desc = ed.input_description.clone();
        self.aut_name_input
            .update(cx, |input, cx| input.restore_text(name, cx));
        self.aut_once_datetime_input
            .update(cx, |input, cx| input.restore_text(once, cx));
        self.aut_time_of_day_input
            .update(cx, |input, cx| input.restore_text(time, cx));
        self.aut_days_of_month_input
            .update(cx, |input, cx| input.restore_text(days, cx));
        self.aut_interval_minutes_input
            .update(cx, |input, cx| input.restore_text(interval, cx));
        self.aut_skip_date_from_input
            .update(cx, |input, cx| input.restore_text(skip_from, cx));
        self.aut_skip_date_to_input
            .update(cx, |input, cx| input.restore_text(skip_to, cx));
        self.aut_prompt_input
            .update(cx, |input, cx| input.restore_text(prompt, cx));
        self.aut_input_title_input
            .update(cx, |input, cx| input.restore_text(title, cx));
        self.aut_input_desc_input
            .update(cx, |input, cx| input.restore_text(desc, cx));
        self.sync_workflow_step_inputs_to_active_step(cx);
    }

    /// Clears all automation modal inputs (called when any modal closes).
    pub(crate) fn clear_automation_modal_inputs(&mut self, cx: &mut Context<Self>) {
        for input in [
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
        ] {
            input.update(cx, |view, cx| view.restore_text(String::new(), cx));
        }
    }

    /// Pulls the live `ComposerView` contents back into the editor draft before submit.
    fn flush_automation_editor_inputs(&mut self, cx: &Context<Self>) {
        self.flush_workflow_modal_inputs_to_draft(cx);
        let Some(ed) = self.state.automations.editor.as_mut() else {
            return;
        };
        ed.name = self.aut_name_input.read(cx).content().to_string();
        ed.once_datetime_input = self.aut_once_datetime_input.read(cx).content().to_string();
        ed.time_of_day_input = self.aut_time_of_day_input.read(cx).content().to_string();
        ed.days_of_month_input = self.aut_days_of_month_input.read(cx).content().to_string();
        ed.interval_minutes_input = self
            .aut_interval_minutes_input
            .read(cx)
            .content()
            .to_string();
        ed.skip_date_from_input = self.aut_skip_date_from_input.read(cx).content().to_string();
        ed.skip_date_to_input = self.aut_skip_date_to_input.read(cx).content().to_string();
        ed.prompt = self.aut_prompt_input.read(cx).content().to_string();
        ed.input_title = self.aut_input_title_input.read(cx).content().to_string();
        ed.input_description = self.aut_input_desc_input.read(cx).content().to_string();
    }

    /// Routes a text-input change into the matching editor draft field.
    pub(crate) fn handle_automation_editor_text_changed(
        &mut self,
        field: AutomationEditorField,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if self.state.active_modal != ActiveModal::AutomationJobEditor {
            return;
        }
        let Some(ed) = self.state.automations.editor.as_mut() else {
            return;
        };
        ed.focused_field = Some(field);
        let is_skip_field = matches!(
            field,
            AutomationEditorField::SkipDateFrom | AutomationEditorField::SkipDateTo
        );
        let slot = match field {
            AutomationEditorField::Name => &mut ed.name,
            AutomationEditorField::OnceDateTime => &mut ed.once_datetime_input,
            AutomationEditorField::TimeOfDay => &mut ed.time_of_day_input,
            AutomationEditorField::DaysOfMonth => &mut ed.days_of_month_input,
            AutomationEditorField::IntervalMinutes => &mut ed.interval_minutes_input,
            AutomationEditorField::SkipDateFrom => &mut ed.skip_date_from_input,
            AutomationEditorField::SkipDateTo => &mut ed.skip_date_to_input,
            AutomationEditorField::Prompt => &mut ed.prompt,
            AutomationEditorField::InputTitle => &mut ed.input_title,
            AutomationEditorField::InputDescription => &mut ed.input_description,
        };
        if *slot != text {
            *slot = text;
            if is_skip_field {
                ed.skip_date_error = None;
            }
            ed.error = None;
            cx.notify();
        }
    }

    /// Submits the editor draft to `create_job` / `update_job` on the background executor.
    fn submit_automation_job_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.state.automations.editor.as_ref() else {
            return;
        };
        if ed.submitting {
            return;
        }
        self.flush_automation_editor_inputs(cx);
        let calendar = SystemLocalCalendar;
        let editing_id = self
            .state
            .automations
            .editor
            .as_ref()
            .and_then(|ed| ed.editing_job_id.clone());
        let payload = match editing_id.clone() {
            Some(id) => self.state.automations.editor.as_ref().map(|ed| {
                ed.build_update_patch(&calendar)
                    .map(|patch| AutomationEditorPayload::Update(id.clone(), patch))
            }),
            None => self.state.automations.editor.as_ref().map(|ed| {
                ed.build_create_input(&calendar)
                    .map(AutomationEditorPayload::Create)
            }),
        };
        let payload = match payload {
            Some(Ok(payload)) => payload,
            Some(Err(err)) => {
                if let Some(ed) = self.state.automations.editor.as_mut() {
                    ed.error = Some(err);
                }
                cx.notify();
                return;
            }
            None => return,
        };
        let Some(engine) = self.server_handle.as_ref().map(|h| h.automation_engine()) else {
            apply_automation_engine_availability(&mut self.state.automations, false);
            if let Some(ed) = self.state.automations.editor.as_mut() {
                ed.error = Some(automation_offline_banner_text().to_string());
            }
            cx.notify();
            return;
        };

        if let Some(ed) = self.state.automations.editor.as_mut() {
            ed.submitting = true;
            ed.error = None;
        }
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match payload {
                        AutomationEditorPayload::Create(input) => {
                            engine.create_job(input)?;
                        }
                        AutomationEditorPayload::Update(id, patch) => {
                            engine.update_job(&id, patch)?;
                        }
                    }
                    let jobs = engine.list_jobs()?;
                    let runs = engine.list_runs(None, Some(MAX_AUTOMATION_RUNS_IN_STATE))?;
                    Ok::<_, AutomationError>((jobs, runs))
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                if let Some(ed) = view.state.automations.editor.as_mut() {
                    ed.submitting = false;
                }
                match result {
                    Ok((jobs, runs)) => {
                        view.apply_automation_snapshot(jobs, runs);
                        view.state.automations.editor = None;
                        if view.state.active_modal == ActiveModal::AutomationJobEditor {
                            view.close_active_modal(window, cx);
                        }
                    }
                    Err(err) => {
                        if let Some(ed) = view.state.automations.editor.as_mut() {
                            ed.error = Some(format_automation_error(&err));
                        } else {
                            view.state.automations.error = Some(format_automation_error(&err));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Toggles a job's `enabled` flag via `update_job` on the background executor.
    fn handle_automation_toggle_job(&mut self, job_id: String, cx: &mut Context<Self>) {
        if !self.state.automations.engine_available
            || self.state.automations.toggling_job_id.is_some()
        {
            return;
        }
        let Some(job) = self
            .state
            .automations
            .jobs
            .iter()
            .find(|job| job.id == job_id)
            .cloned()
        else {
            return;
        };
        let Some(engine) = self.server_handle.as_ref().map(|h| h.automation_engine()) else {
            apply_automation_engine_availability(&mut self.state.automations, false);
            cx.notify();
            return;
        };
        self.state.automations.toggling_job_id = Some(job_id.clone());
        self.state.automations.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    engine.update_job(
                        &job_id,
                        AutomationJobPatch {
                            enabled: Some(!job.enabled),
                            ..Default::default()
                        },
                    )?;
                    let jobs = engine.list_jobs()?;
                    let runs = engine.list_runs(None, Some(MAX_AUTOMATION_RUNS_IN_STATE))?;
                    Ok::<_, AutomationError>((jobs, runs))
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.automations.toggling_job_id = None;
                match result {
                    Ok((jobs, runs)) => view.apply_automation_snapshot(jobs, runs),
                    Err(err) => {
                        view.state.automations.error = Some(format_automation_error(&err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Triggers an immediate manual run via `run_now` on the background executor.
    fn handle_automation_run_now(&mut self, job_id: String, cx: &mut Context<Self>) {
        if !self.state.automations.engine_available
            || self.state.automations.running_job_id.is_some()
        {
            return;
        }
        let Some(engine) = self.server_handle.as_ref().map(|h| h.automation_engine()) else {
            apply_automation_engine_availability(&mut self.state.automations, false);
            cx.notify();
            return;
        };
        self.state.automations.running_job_id = Some(job_id.clone());
        self.state.automations.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    engine.run_now(&job_id)?;
                    let jobs = engine.list_jobs()?;
                    let runs = engine.list_runs(None, Some(MAX_AUTOMATION_RUNS_IN_STATE))?;
                    Ok::<_, AutomationError>((jobs, runs))
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.automations.running_job_id = None;
                match result {
                    Ok((jobs, runs)) => view.apply_automation_snapshot(jobs, runs),
                    Err(err) => {
                        view.state.automations.error = Some(format_automation_error(&err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the inline delete-confirmation modal for a job.
    fn handle_automation_request_delete(
        &mut self,
        job_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self
            .state
            .automations
            .jobs
            .iter()
            .find(|job| job.id == job_id)
            .map(|job| job.name.clone())
        else {
            return;
        };
        self.capture_previous_focus(window, cx);
        self.state.automations.confirm_delete_job = Some((job_id, name));
        self.state.open_modal(ActiveModal::AutomationDeleteConfirm);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Confirms and executes `delete_job` on the background executor.
    pub(crate) fn handle_automation_confirm_delete(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((job_id, _)) = self.state.automations.confirm_delete_job.clone() else {
            return;
        };
        if self.state.automations.deleting_job_id.is_some() {
            return;
        }
        let Some(engine) = self.server_handle.as_ref().map(|h| h.automation_engine()) else {
            apply_automation_engine_availability(&mut self.state.automations, false);
            cx.notify();
            return;
        };
        self.state.automations.deleting_job_id = Some(job_id.clone());
        self.state.automations.error = None;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    engine.delete_job(&job_id)?;
                    let jobs = engine.list_jobs()?;
                    let runs = engine.list_runs(None, Some(MAX_AUTOMATION_RUNS_IN_STATE))?;
                    Ok::<_, AutomationError>((jobs, runs))
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                view.state.automations.deleting_job_id = None;
                match result {
                    Ok((jobs, runs)) => {
                        view.apply_automation_snapshot(jobs, runs);
                        view.state.automations.confirm_delete_job = None;
                        if view.state.active_modal == ActiveModal::AutomationDeleteConfirm {
                            view.close_active_modal(window, cx);
                        }
                    }
                    Err(err) => {
                        view.state.automations.error = Some(format_automation_error(&err));
                        view.state.automations.confirm_delete_job = None;
                        if view.state.active_modal == ActiveModal::AutomationDeleteConfirm {
                            view.close_active_modal(window, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Toggles the expanded run-history section for a job card.
    fn handle_automation_toggle_history(&mut self, job_id: String, cx: &mut Context<Self>) {
        self.state.automations.toggle_history(&job_id);
        cx.notify();
    }

    /// Jumps from a run-history row to the target session in `ChatViewMode::Chat`.
    fn handle_automation_open_session(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sid = session_id.trim().to_string();
        if sid.is_empty() {
            return;
        }
        let sid_for_select = sid.clone();
        self.update_selection_and_notify(cx, move |state| {
            state.select_session_from_spotlight(&sid_for_select);
        });
        self.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Jumps from a run-history row to the workflow run on `WorkflowTab::Runs`.
    fn handle_automation_open_workflow_run(
        &mut self,
        run_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rid = run_id.trim().to_string();
        if rid.is_empty() {
            return;
        }
        self.handle_open_workflows(WorkflowTab::Runs, Some(rid), window, cx);
    }

    // ------------------------------------------------------------------
    // Rendering
    // ------------------------------------------------------------------

    /// Renders the Schedules tab body (engine state, Keep-Awake banner, job cards).
    pub(crate) fn render_automation_schedules_tab(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ui = &self.state.automations;
        let calendar = SystemLocalCalendar;

        let mut list = div()
            .id("aut-schedules-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.aut_schedules_scroll)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0));

        if !ui.engine_available {
            return list.child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(520.0))
                            .max_w_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(10.0))
                            .p(px(24.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_card)
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("Bộ lập lịch chưa khả dụng"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(
                                        "Máy chủ nội bộ chưa khởi tạo AutomationEngine. Các lịch đã tạo trước đó vẫn được lưu trong cơ sở dữ liệu và sẽ chạy lại khi engine được bật.",
                                    ),
                            )
                            .child(
                                workflow_action_button(
                                    "aut-retry-engine-btn",
                                    "Thử lại",
                                    0x2563eb,
                                    0x1d4ed8,
                                    0xffffff,
                                    false,
                                 p,)
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.refresh_automations_from_engine(cx);
                                })),
                            ),
                    ),
            );
        }

        if ui.has_enabled_jobs() && !self.keep_awake_enabled {
            list = list.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                            .child(format!(
                                "{} lịch đang bật nhưng Keep-Awake đang tắt — máy có thể ngủ và làm trễ các lần chạy theo lịch.",
                                ui.enabled_count()
                            )),
                    )
                    .child(
                        workflow_action_button(
                            "aut-enable-keep-awake-btn",
                            "Bật Keep-Awake",
                            0x2563eb,
                            0x1d4ed8,
                            0xffffff,
                            self.keep_awake_pending,
                         p,)
                        .when(!self.keep_awake_pending, |btn| {
                            btn.on_click(cx.listener(|this, _event, _window, cx| {
                                this.toggle_keep_awake(cx);
                            }))
                        }),
                    ),
            );
        }

        if let Some(err) = ui.error.as_deref() {
            list = list.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(metadata_error_banner(err, p))
                    .child(
                        div()
                            .id("aut-dismiss-error")
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .hover(|style| style.bg(p.status_negative_surface))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.automations.error = None;
                                cx.notify();
                            }))
                            .child("✕"),
                    ),
            );
        }

        let toolbar = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                workflow_action_button(
                    "aut-new-job-btn",
                    "+ Tạo lịch mới",
                    0x2563eb,
                    0x1d4ed8,
                    0xffffff,
                    ui.loading,
                    p,
                )
                .when(!ui.loading, |btn| {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.open_automation_job_editor(None, window, cx);
                    }))
                }),
            )
            .child(
                workflow_action_button(
                    "aut-refresh-btn",
                    "↻",
                    0x27272a,
                    0x3f3f46,
                    0xe4e4e7,
                    ui.loading,
                    p,
                )
                .when(!ui.loading, |btn| {
                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                        this.refresh_automations_from_engine(cx);
                    }))
                }),
            );
        list = list.child(toolbar);

        if ui.jobs.is_empty() {
            return list.child(empty_state_card(
                "Chưa có lịch tự động nào. Bấm \"+ Tạo lịch mới\" để tạo lịch chạy phiên hoặc workflow theo giờ đã định.",
            ));
        }

        for (idx, job) in ui.sorted_jobs().into_iter().enumerate() {
            list = list.child(self.render_automation_job_card(job, idx, &calendar, cx));
        }

        list
    }

    /// Renders a single automation job card with badges, summaries, controls, and history.
    fn render_automation_job_card(
        &self,
        job: &AutomationJob,
        idx: usize,
        calendar: &SystemLocalCalendar,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ui = &self.state.automations;
        let job_id = job.id.clone();
        let is_focused = ui.focused_job_id.as_deref() == Some(job.id.as_str());
        let busy_toggle = ui.toggling_job_id.as_deref() == Some(job.id.as_str());
        let busy_run = ui.running_job_id.as_deref() == Some(job.id.as_str());
        let card_busy = busy_toggle || busy_run;

        let mut badges = div().flex().flex_wrap().items_center().gap(px(6.0));
        if job.enabled {
            badges = badges.child(workflow_badge("Đang bật", 0x22c55e, p));
        } else {
            badges = badges.child(workflow_badge("Đang tắt", 0x71717a, p));
            if job.imported_from_hub {
                badges = badges.child(workflow_badge("Từ hub.db — bật để kích hoạt", 0xf59e0b, p));
            }
        }
        if job.auto_approve {
            badges = badges.child(workflow_badge("Auto-Approve", 0x3b82f6, p));
        }

        let schedule_label = format_automation_schedule_summary(&job.schedule, calendar);
        let mut meta = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .text_xs()
            .text_color(p.text_muted)
            .child(automation_action_summary(job));
        if !job.action.project_name.trim().is_empty() {
            meta = meta.child(format!("· {}", job.action.project_name));
        }

        let mut status_line = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .text_xs()
            .child(
                div()
                    .text_color(p.text_secondary)
                    .child(automation_next_run_label(job, calendar)),
            );
        if let Some(last_status) = job.last_run_status {
            status_line = status_line.child(workflow_badge(
                automation_run_status_label(last_status),
                run_status_badge_color(last_status),
                p,
            ));
            if let Some(last_ms) = job.last_run_at_ms.filter(|ms| *ms > 0) {
                status_line = status_line.child(
                    div()
                        .text_color(p.text_muted)
                        .child(format_local_datetime_short(last_ms, calendar)),
                );
            }
        }

        let mut card = div()
            .w_full()
            .flex_shrink_0()
            .p(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(if is_focused {
                gpui::Rgba {
                    a: 0.42,
                    ..crate::theme::status_ink_for_hex(0x14b8a6, p)
                }
            } else {
                p.border_hairline
            })
            .bg(if is_focused {
                crate::theme::status_tint_for_hex(0x0f1a19, 0.16, p)
            } else {
                p.bg_card
            })
            .flex()
            .flex_col()
            .gap(px(8.0))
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
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text_primary)
                                            .child(job.name.clone()),
                                    )
                                    .child(badges),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(schedule_label),
                            )
                            .child(meta)
                            .child(status_line),
                    ),
            );

        if !job.last_run_message.trim().is_empty() {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(truncate_chars(job.last_run_message.trim(), 200)),
            );
        }

        // History rows (up to AUTOMATION_HISTORY_PREVIEW_LIMIT).
        let expanded = ui.expanded_history_ids.contains(job.id.as_str());
        if expanded {
            let mut history = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card);
            let mut shown = 0usize;
            for run in ui.runs_for_job(&job.id) {
                if shown >= AUTOMATION_HISTORY_PREVIEW_LIMIT {
                    break;
                }
                shown = shown.saturating_add(1);
                history = history.child(self.render_automation_run_row(run, idx, shown, cx));
            }
            card = card.child(history);
        }

        let run_count = ui.runs_for_job(&job.id).len();
        let history_label = if expanded {
            "Ẩn lịch sử".to_string()
        } else {
            format!("Lịch sử ({run_count})")
        };

        let toggle_label = if busy_toggle {
            "Đang xử lý...".to_string()
        } else if job.enabled {
            "Tắt".to_string()
        } else {
            "Bật".to_string()
        };
        let toggle_id = job_id.clone();
        let run_id = job_id.clone();
        let edit_id = job_id.clone();
        let del_id = job_id.clone();
        let hist_id = job_id.clone();

        let mut controls = div().flex().flex_wrap().items_center().gap(px(6.0));
        controls = controls.child(
            workflow_action_button(
                ("aut-toggle-btn", idx),
                toggle_label,
                if job.enabled { 0x27272a } else { 0x16a34a },
                if job.enabled { 0x3f3f46 } else { 0x15803d },
                0xe4e4e7,
                card_busy,
                p,
            )
            .when(!card_busy, |btn| {
                btn.on_click(cx.listener(move |this, _event, _window, cx| {
                    this.handle_automation_toggle_job(toggle_id.clone(), cx);
                }))
            }),
        );
        controls = controls.child(
            workflow_action_button(
                ("aut-run-now-btn", idx),
                if busy_run {
                    "Đang chạy..."
                } else {
                    "Chạy ngay"
                },
                0x2563eb,
                0x1d4ed8,
                0xffffff,
                card_busy,
                p,
            )
            .when(!card_busy, |btn| {
                btn.on_click(cx.listener(move |this, _event, _window, cx| {
                    this.handle_automation_run_now(run_id.clone(), cx);
                }))
            }),
        );
        controls = controls.child(
            workflow_action_button(
                ("aut-edit-btn", idx),
                "Sửa",
                0x27272a,
                0x3f3f46,
                0xe4e4e7,
                card_busy,
                p,
            )
            .when(!card_busy, |btn| {
                btn.on_click(cx.listener(move |this, _event, window, cx| {
                    this.open_automation_job_editor(Some(edit_id.clone()), window, cx);
                }))
            }),
        );
        controls = controls.child(
            workflow_action_button(
                ("aut-delete-btn", idx),
                "Xóa",
                0xdc2626,
                0xb91c1c,
                0xffffff,
                card_busy,
                p,
            )
            .when(!card_busy, |btn| {
                btn.on_click(cx.listener(move |this, _event, window, cx| {
                    this.handle_automation_request_delete(del_id.clone(), window, cx);
                }))
            }),
        );
        controls = controls.child(
            workflow_action_button(
                ("aut-history-btn", idx),
                history_label,
                0x27272a,
                0x3f3f46,
                0xa1a1aa,
                false,
                p,
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.handle_automation_toggle_history(hist_id.clone(), cx);
            })),
        );

        card.child(controls)
    }

    /// Renders one run-history row with status, timing, notes, and jump buttons.
    fn render_automation_run_row(
        &self,
        run: &AutomationRun,
        job_idx: usize,
        row_idx: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let calendar = SystemLocalCalendar;
        let mut row = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .p(px(6.0))
            .rounded(px(5.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(workflow_badge(
                        automation_run_status_label(run.status),
                        run_status_badge_color(run.status),
                        p,
                    ))
                    .child(div().text_xs().text_color(p.text_muted).child(format!(
                        "{} · {}",
                        automation_trigger_source_label(run.trigger_source),
                        format_local_datetime_short(run.started_at_ms, &calendar)
                    ))),
            );

        if !run.skip_reason.trim().is_empty() {
            row = row.child(
                div()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                    .child(format!("Bỏ qua: {}", run.skip_reason.trim())),
            );
        }
        if !run.message.trim().is_empty() {
            row = row.child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(truncate_chars(run.message.trim(), 200)),
            );
        }

        let mut links = div().flex().items_center().gap(px(8.0));
        let mut has_link = false;
        let session_id = run.session_id.trim().to_string();
        if !session_id.is_empty() {
            has_link = true;
            let sid = session_id.clone();
            links = links.child(
                div()
                    .id(("aut-run-open-session", job_idx * 100 + row_idx))
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0x60a5fa, p))
                    .cursor_pointer()
                    .hover(|style| style.bg(crate::theme::status_tint_for_hex(0x1c1c22, 0.16, p)))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.handle_automation_open_session(sid.clone(), window, cx);
                    }))
                    .child("Mở phiên →"),
            );
        }
        let workflow_run_id = run.workflow_run_id.trim().to_string();
        if !workflow_run_id.is_empty() {
            has_link = true;
            let rid = workflow_run_id.clone();
            links = links.child(
                div()
                    .id(("aut-run-open-wf", job_idx * 100 + row_idx))
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0x60a5fa, p))
                    .cursor_pointer()
                    .hover(|style| style.bg(crate::theme::status_tint_for_hex(0x1c1c22, 0.16, p)))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.handle_automation_open_workflow_run(rid.clone(), window, cx);
                    }))
                    .child("Xem workflow →"),
            );
        }
        if !has_link && run.skip_reason.trim().is_empty() && run.message.trim().is_empty() {
            links = links.child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Không có chi tiết bổ sung."),
            );
        }
        row.child(links)
    }

    /// Renders the Create/Edit automation job modal (IME-safe `ComposerView` inputs).
    pub(crate) fn render_automation_job_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let draft = match self.state.automations.editor.as_ref() {
            Some(draft) => draft,
            None => {
                return div()
                    .id("automation-job-editor-modal")
                    .w(px(720.0))
                    .max_w_full()
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.bg_card)
                    .p(px(16.0));
            }
        };
        let is_editing = draft.editing_job_id.is_some();
        let submitting = draft.submitting;
        let calendar = SystemLocalCalendar;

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
                        "Sửa Lịch tự động"
                    } else {
                        "Tạo Lịch tự động"
                    }),
            )
            .child(
                div()
                    .id("aut-modal-close")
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

        if let Some(err) = draft.error.as_deref() {
            body = body.child(metadata_error_banner(err, p));
        }

        // -- Name & enabled -------------------------------------------------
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
                            .child("Tên lịch *"),
                    )
                    .child(self.aut_name_input.clone()),
            )
            .child(
                div().flex().items_center().gap(px(8.0)).child(
                    header_button(
                        "aut-enabled-toggle",
                        if draft.enabled {
                            "☑ Lịch đang bật"
                        } else {
                            "☐ Lịch đang tắt"
                        },
                        draft.enabled,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(ed) = this.state.automations.editor.as_mut() {
                            ed.enabled = !ed.enabled;
                            cx.notify();
                        }
                    })),
                ),
            );

        // -- Schedule kind chips ---------------------------------------------
        let mut kind_row = div().flex().flex_wrap().items_center().gap(px(6.0));
        for (kidx, kind) in SCHEDULE_KINDS.iter().enumerate() {
            let picked = draft.schedule_kind == *kind;
            let kind_val = *kind;
            kind_row = kind_row.child(
                automation_chip_button(("aut-kind", kidx), schedule_kind_label(*kind), picked, p)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if let Some(ed) = this.state.automations.editor.as_mut() {
                            ed.schedule_kind = kind_val;
                            ed.error = None;
                            cx.notify();
                        }
                    })),
            );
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
                        .child("Lịch chạy"),
                )
                .child(kind_row),
        );

        match draft.schedule_kind {
            AutomationScheduleKind::Once => {
                body = body.child(self.render_automation_once_inputs(cx));
            }
            AutomationScheduleKind::Daily => {
                body = body.child(self.render_automation_time_input(cx));
            }
            AutomationScheduleKind::Weekly => {
                body = body
                    .child(self.render_automation_time_input(cx))
                    .child(self.render_automation_weekday_chips(cx));
            }
            AutomationScheduleKind::Monthly => {
                body = body.child(self.render_automation_time_input(cx)).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child("Ngày trong tháng (phân tách bởi dấu phẩy, VD: 1, 15)"),
                        )
                        .child(self.aut_days_of_month_input.clone()),
                );
            }
            AutomationScheduleKind::Interval => {
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child("Khoảng cách (số phút, 1–43200)"),
                        )
                        .child(self.aut_interval_minutes_input.clone()),
                );
            }
        }

        if draft.schedule_kind != AutomationScheduleKind::Once {
            body = body.child(self.render_automation_skip_section(draft.schedule_kind, cx));
        }

        // Live next-run preview.
        let preview = draft.preview_next_run_label(now_epoch_ms(), &calendar);
        body = body.child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(match &preview {
                    Ok(_) => crate::theme::status_ink_for_hex(0x4ade80, p),
                    Err(_) => crate::theme::status_ink_for_hex(0xfca5a5, p),
                })
                .child(match preview {
                    Ok(label) => label,
                    Err(err) => err,
                }),
        );

        // -- Action kind ------------------------------------------------------
        let action_kind_row = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                automation_chip_button(
                    "aut-action-session",
                    "Phiên làm việc",
                    draft.action_kind == AutomationActionKind::Session,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    if let Some(ed) = this.state.automations.editor.as_mut() {
                        ed.action_kind = AutomationActionKind::Session;
                        cx.notify();
                    }
                })),
            )
            .child(
                automation_chip_button(
                    "aut-action-workflow",
                    "Workflow",
                    draft.action_kind == AutomationActionKind::Workflow,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    if let Some(ed) = this.state.automations.editor.as_mut() {
                        ed.action_kind = AutomationActionKind::Workflow;
                        cx.notify();
                    }
                })),
            )
            .child(
                automation_chip_button(
                    "aut-action-script",
                    "Script (0-token)",
                    draft.action_kind == AutomationActionKind::Script,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.reload_scripts_from_store();
                    if let Some(ed) = this.state.automations.editor.as_mut() {
                        ed.action_kind = AutomationActionKind::Script;
                        cx.notify();
                    }
                })),
            );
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
                        .child("Hành động khi đến giờ"),
                )
                .child(action_kind_row),
        );

        if draft.action_kind == AutomationActionKind::Session {
            let mode_row = div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    automation_chip_button(
                        "aut-mode-new",
                        "Phiên mới",
                        draft.session_mode == AutomationSessionMode::New,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(ed) = this.state.automations.editor.as_mut() {
                            ed.session_mode = AutomationSessionMode::New;
                            cx.notify();
                        }
                    })),
                )
                .child(
                    automation_chip_button(
                        "aut-mode-existing",
                        "Phiên có sẵn",
                        draft.session_mode == AutomationSessionMode::Existing,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(ed) = this.state.automations.editor.as_mut() {
                            ed.session_mode = AutomationSessionMode::Existing;
                            cx.notify();
                        }
                    })),
                );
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
                            .child("Chế độ phiên"),
                    )
                    .child(mode_row),
            );

            if draft.session_mode == AutomationSessionMode::New {
                body = body
                    .child(self.render_automation_project_picker(cx))
                    .child(self.render_automation_group_picker(cx));
            } else {
                body = body.child(self.render_automation_session_picker(cx));
            }

            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Prompt gửi cho agent *"),
                    )
                    .child(self.aut_prompt_input.clone()),
            );
        } else if draft.action_kind == AutomationActionKind::Workflow {
            body = body
                .child(self.render_automation_template_picker(cx))
                .child(self.render_automation_project_picker(cx))
                .child(self.render_automation_group_picker(cx))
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
                                .child("Tiêu đề workflow ({{title}}, tùy chọn)"),
                        )
                        .child(self.aut_input_title_input.clone()),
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
                                .child("Mô tả workflow ({{description}}, tùy chọn)"),
                        )
                        .child(self.aut_input_desc_input.clone()),
                );
        } else {
            let scripts = self.state.scripts.visible_scripts(&draft.workspace_path);
            let mut script_chips = div().flex().flex_wrap().gap(px(6.0));
            for def in &scripts {
                let selected = draft.script_id == def.id;
                let sid = def.id.clone();
                let scmd = def.command.clone();
                let stimeout = def.timeout_secs;
                script_chips = script_chips.child(
                    automation_chip_button(
                        SharedString::from(format!("aut-script-{}", def.id)),
                        def.name.clone(),
                        selected,
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if let Some(ed) = this.state.automations.editor.as_mut() {
                            ed.script_id = sid.clone();
                            ed.script_command = scmd.clone();
                            ed.script_timeout_secs = Some(stimeout);
                            cx.notify();
                        }
                    })),
                );
            }
            let selected_preview = scripts
                .iter()
                .find(|s| s.id == draft.script_id)
                .map(|s| s.command.clone())
                .or_else(|| {
                    let c = draft.script_command.trim();
                    (!c.is_empty()).then(|| c.to_string())
                });
            let mut script_box = div().flex().flex_col().gap(px(6.0)).child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .child("Chọn script (0-token)"),
            );
            if scripts.is_empty() {
                script_box = script_box.child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Chưa có script nào. Mở Cmd+K → Scripts (0-token) để tạo trước."),
                );
            } else {
                script_box = script_box.child(script_chips);
            }
            if let Some(cmd) = selected_preview {
                script_box = script_box.child(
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
            body = body
                .child(self.render_automation_project_picker(cx))
                .child(script_box);
        }

        // -- Toggles -----------------------------------------------------------
        body = body
            .child(
                div().flex().items_center().gap(px(8.0)).child(
                    header_button(
                        "aut-auto-approve-toggle",
                        if draft.auto_approve {
                            "☑ Auto-Approve: Bật"
                        } else {
                            "☐ Auto-Approve: Tắt"
                        },
                        draft.auto_approve,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(ed) = this.state.automations.editor.as_mut() {
                            ed.auto_approve = !ed.auto_approve;
                            cx.notify();
                        }
                    })),
                ),
            )
            .child(
                div().flex().items_center().gap(px(8.0)).child(
                    header_button(
                        "aut-title-ts-toggle",
                        if draft.title_timestamp {
                            "☑ Gắn thời gian vào tiêu đề"
                        } else {
                            "☐ Gắn thời gian vào tiêu đề"
                        },
                        draft.title_timestamp,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(ed) = this.state.automations.editor.as_mut() {
                            ed.title_timestamp = !ed.title_timestamp;
                            cx.notify();
                        }
                    })),
                ),
            );

        // -- Follow-up chain (optional) ---------------------------------------
        body = body.child(self.render_automation_follow_up_section(submitting, cx));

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
                    "aut-submit-cancel-btn",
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
                    "aut-submit-btn",
                    if submitting {
                        "Đang lưu..."
                    } else if is_editing {
                        "Lưu thay đổi"
                    } else {
                        "Tạo lịch"
                    },
                    0x2563eb,
                    0x1d4ed8,
                    0xffffff,
                    submitting,
                    p,
                )
                .when(!submitting, |btn| {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.submit_automation_job_editor(window, cx);
                    }))
                }),
            );

        div()
            .id("automation-job-editor-modal")
            .w(px(720.0))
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
                    .id("aut-modal-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&self.wf_modal_scroll)
                    .child(body),
            )
            .child(footer)
    }

    /// Renders the multi-timestamp editor for `Once` schedules.
    fn render_automation_once_inputs(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let slots = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| ed.once_run_ats.clone())
            .unwrap_or_default();
        let at_limit = slots.len() >= MAX_AUTOMATION_RUN_ATS;
        let mut container = div().flex().flex_col().gap(px(6.0)).child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .child(format!(
                    "Ngày giờ chạy (YYYY-MM-DD HH:MM, tối đa {MAX_AUTOMATION_RUN_ATS} mốc)"
                )),
        );
        if !slots.is_empty() {
            let mut chips = div().flex().flex_wrap().items_center().gap(px(6.0));
            for (sidx, label) in slots.iter().enumerate() {
                chips = chips.child(
                    automation_chip_button(("aut-once-chip", sidx), format!("{label} ×"), true, p)
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            if let Some(ed) = this.state.automations.editor.as_mut() {
                                ed.remove_once_run_at(sidx);
                                cx.notify();
                            }
                        })),
                );
            }
            container = container.child(chips);
        }
        container.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(self.aut_once_datetime_input.clone()),
                )
                .child(
                    workflow_action_button(
                        "aut-once-add-btn",
                        "+ Thêm mốc",
                        0x27272a,
                        0x3f3f46,
                        0xe4e4e7,
                        at_limit,
                        p,
                    )
                    .when(!at_limit, |btn| {
                        btn.on_click(cx.listener(|this, _event, _window, cx| {
                            let calendar = SystemLocalCalendar;
                            let text = this.aut_once_datetime_input.read(cx).content().to_string();
                            let added = if let Some(ed) = this.state.automations.editor.as_mut() {
                                ed.once_datetime_input = text;
                                match ed.add_once_run_at(&calendar) {
                                    Ok(()) => true,
                                    Err(err) => {
                                        ed.error = Some(err);
                                        false
                                    }
                                }
                            } else {
                                false
                            };
                            if added {
                                this.aut_once_datetime_input
                                    .update(cx, |input, cx| input.restore_text(String::new(), cx));
                            }
                            cx.notify();
                        }))
                    }),
                ),
        )
    }

    /// Renders the multi-slot HH:MM editor shared by Daily/Weekly/Monthly schedules.
    fn render_automation_time_input(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let slots = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| ed.times_of_day.clone())
            .unwrap_or_default();
        let at_limit = slots.len() >= MAX_AUTOMATION_TIMES_OF_DAY;
        let mut container = div().flex().flex_col().gap(px(6.0)).child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .child(format!(
                    "Khung giờ chạy (HH:MM, tối đa {MAX_AUTOMATION_TIMES_OF_DAY} khung giờ)"
                )),
        );
        if !slots.is_empty() {
            let mut chips = div().flex().flex_wrap().items_center().gap(px(6.0));
            for (tidx, label) in slots.iter().enumerate() {
                chips = chips.child(
                    automation_chip_button(("aut-time-chip", tidx), format!("{label} ×"), true, p)
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            if let Some(ed) = this.state.automations.editor.as_mut() {
                                ed.remove_time_of_day(tidx);
                                cx.notify();
                            }
                        })),
                );
            }
            container = container.child(chips);
        }
        container.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(self.aut_time_of_day_input.clone()),
                )
                .child(
                    workflow_action_button(
                        "aut-time-add-btn",
                        "+ Thêm giờ",
                        0x27272a,
                        0x3f3f46,
                        0xe4e4e7,
                        at_limit,
                        p,
                    )
                    .when(!at_limit, |btn| {
                        btn.on_click(cx.listener(|this, _event, _window, cx| {
                            let text = this.aut_time_of_day_input.read(cx).content().to_string();
                            let added = if let Some(ed) = this.state.automations.editor.as_mut() {
                                ed.time_of_day_input = text;
                                match ed.add_time_of_day() {
                                    Ok(()) => true,
                                    Err(err) => {
                                        ed.error = Some(err);
                                        false
                                    }
                                }
                            } else {
                                false
                            };
                            if added {
                                this.aut_time_of_day_input
                                    .update(cx, |input, cx| input.restore_text(String::new(), cx));
                            }
                            cx.notify();
                        }))
                    }),
                ),
        )
    }

    /// Renders `skipWeekdays` (Daily/Monthly/Interval) and `skipDates` (all except Once).
    fn render_automation_skip_section(
        &self,
        kind: AutomationScheduleKind,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let (skip_weekdays, skip_dates, skip_error) = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| {
                (
                    ed.skip_weekdays.clone(),
                    ed.skip_dates.clone(),
                    ed.skip_date_error.clone(),
                )
            })
            .unwrap_or_default();
        let show_weekdays = matches!(
            kind,
            AutomationScheduleKind::Daily
                | AutomationScheduleKind::Monthly
                | AutomationScheduleKind::Interval
        );
        let at_limit = skip_dates.len() >= MAX_AUTOMATION_SKIP_DATES;

        let mut section = div()
            .p(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_secondary)
                    .child("Ngày loại trừ (tùy chọn)"),
            );

        if show_weekdays {
            let mut wd_chips = div().flex().flex_wrap().items_center().gap(px(6.0));
            for (didx, label) in WEEKDAY_CHIP_LABELS.iter().enumerate() {
                let day_val = didx as u8;
                let picked = skip_weekdays.contains(&day_val);
                wd_chips = wd_chips.child(
                    automation_chip_button(("aut-skip-wd", didx), *label, picked, p).on_click(
                        cx.listener(move |this, _event, _window, cx| {
                            if let Some(ed) = this.state.automations.editor.as_mut() {
                                ed.toggle_skip_weekday(day_val);
                                cx.notify();
                            }
                        }),
                    ),
                );
            }
            section = section.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Bỏ qua các thứ"),
                    )
                    .child(wd_chips),
            );
        }

        let mut dates_block = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().text_color(p.text_muted).child(format!(
                        "Bỏ qua ngày cụ thể ({}/{MAX_AUTOMATION_SKIP_DATES})",
                        skip_dates.len()
                    )))
                    .when(skip_dates.len() > 1, |row| {
                        row.child(
                            workflow_action_button(
                                "aut-skip-dates-clear",
                                "Xóa tất cả",
                                0x27272a,
                                0x3f3f46,
                                0xfca5a5,
                                false,
                                p,
                            )
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    if let Some(ed) = this.state.automations.editor.as_mut() {
                                        ed.clear_skip_dates();
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.aut_skip_date_from_input.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.aut_skip_date_to_input.clone()),
                    )
                    .child(
                        workflow_action_button(
                            "aut-skip-date-add-btn",
                            "+ Thêm",
                            0x27272a,
                            0x3f3f46,
                            0xe4e4e7,
                            at_limit,
                            p,
                        )
                        .when(!at_limit, |btn| {
                            btn.on_click(cx.listener(|this, _event, _window, cx| {
                                let from =
                                    this.aut_skip_date_from_input.read(cx).content().to_string();
                                let to = this.aut_skip_date_to_input.read(cx).content().to_string();
                                let added = if let Some(ed) = this.state.automations.editor.as_mut()
                                {
                                    ed.skip_date_from_input = from;
                                    ed.skip_date_to_input = to;
                                    ed.add_skip_dates_from_inputs().is_ok()
                                } else {
                                    false
                                };
                                if added {
                                    this.aut_skip_date_from_input.update(cx, |input, cx| {
                                        input.restore_text(String::new(), cx)
                                    });
                                    this.aut_skip_date_to_input.update(cx, |input, cx| {
                                        input.restore_text(String::new(), cx)
                                    });
                                }
                                cx.notify();
                            }))
                        }),
                    ),
            );

        if let Some(err) = skip_error {
            dates_block = dates_block.child(
                div()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err),
            );
        }

        if !skip_dates.is_empty() {
            let mut date_chips = div().flex().flex_wrap().items_center().gap(px(6.0));
            for (didx, date_str) in skip_dates.iter().enumerate() {
                let target = date_str.clone();
                date_chips = date_chips.child(
                    automation_chip_button(
                        ("aut-skip-date-chip", didx),
                        format!("{date_str} ×"),
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if let Some(ed) = this.state.automations.editor.as_mut() {
                            ed.remove_skip_date(&target);
                            cx.notify();
                        }
                    })),
                );
            }
            dates_block = dates_block.child(date_chips);
        }

        section.child(dates_block)
    }

    /// Renders follow-up workflow templates, custom follow-up steps (reusing workflow step editor),
    /// and the execution chain preview.
    fn render_automation_follow_up_section(&self, submitting: bool, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let (templates, selected_ids, selected_labels, preview) = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| {
                let labels: Vec<String> = (0..ed.follow_up_template_ids.len())
                    .map(|i| ed.follow_up_template_label(i))
                    .collect();
                (
                    ed.templates.clone(),
                    ed.follow_up_template_ids.clone(),
                    labels,
                    ed.follow_up_chain_preview(),
                )
            })
            .unwrap_or_default();

        let mut section = div()
            .p(px(10.0))
            .rounded(px(8.0))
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
                    .child("Chuỗi tiếp nối (Follow-up, tùy chọn)"),
            );

        // Selected follow-up workflow templates.
        let mut tpl_block = div().flex().flex_col().gap(px(6.0)).child(
            div().text_xs().text_color(p.text_muted).child(format!(
                "Workflow templates tiếp nối ({}/{MAX_AUTOMATION_FOLLOW_UP_TEMPLATES})",
                selected_ids.len()
            )),
        );
        if !selected_labels.is_empty() {
            let mut list = div().flex().flex_col().gap(px(4.0));
            let total = selected_labels.len();
            for (fidx, label) in selected_labels.iter().enumerate() {
                let up_disabled = submitting || fidx == 0;
                let down_disabled = submitting || fidx + 1 >= total;
                list = list.child(
                    div()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .child(format!("{}. {label}", fidx + 1)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    workflow_action_button(
                                        ("aut-fu-tpl-up", fidx),
                                        "↑",
                                        0x27272a,
                                        0x3f3f46,
                                        0xe4e4e7,
                                        up_disabled,
                                        p,
                                    )
                                    .when(
                                        !up_disabled,
                                        |btn| {
                                            btn.on_click(cx.listener(
                                                move |this, _event, _window, cx| {
                                                    if let Some(ed) =
                                                        this.state.automations.editor.as_mut()
                                                    {
                                                        ed.move_follow_up_template(fidx, true);
                                                        cx.notify();
                                                    }
                                                },
                                            ))
                                        },
                                    ),
                                )
                                .child(
                                    workflow_action_button(
                                        ("aut-fu-tpl-down", fidx),
                                        "↓",
                                        0x27272a,
                                        0x3f3f46,
                                        0xe4e4e7,
                                        down_disabled,
                                        p,
                                    )
                                    .when(
                                        !down_disabled,
                                        |btn| {
                                            btn.on_click(cx.listener(
                                                move |this, _event, _window, cx| {
                                                    if let Some(ed) =
                                                        this.state.automations.editor.as_mut()
                                                    {
                                                        ed.move_follow_up_template(fidx, false);
                                                        cx.notify();
                                                    }
                                                },
                                            ))
                                        },
                                    ),
                                )
                                .child(
                                    workflow_action_button(
                                        ("aut-fu-tpl-del", fidx),
                                        "×",
                                        0x7f1d1d,
                                        0x991b1b,
                                        0xfecaca,
                                        submitting,
                                        p,
                                    )
                                    .when(!submitting, |btn| {
                                        btn.on_click(cx.listener(
                                            move |this, _event, _window, cx| {
                                                if let Some(ed) =
                                                    this.state.automations.editor.as_mut()
                                                {
                                                    ed.remove_follow_up_template(fidx);
                                                    cx.notify();
                                                }
                                            },
                                        ))
                                    }),
                                ),
                        ),
                );
            }
            tpl_block = tpl_block.child(list);
        }

        if selected_ids.len() < MAX_AUTOMATION_FOLLOW_UP_TEMPLATES {
            let available: Vec<&WorkflowTemplate> = templates
                .iter()
                .filter(|t| !selected_ids.iter().any(|id| id == &t.id))
                .collect();
            if !available.is_empty() {
                let mut picker = div().flex().flex_wrap().items_center().gap(px(6.0));
                for (aidx, tpl) in available.iter().enumerate() {
                    let tid = tpl.id.clone();
                    let tname = tpl.name.clone();
                    let label = format!(
                        "+ {}",
                        if tpl.name.trim().is_empty() {
                            tpl.id.as_str()
                        } else {
                            tpl.name.trim()
                        }
                    );
                    picker = picker.child(
                        automation_chip_button(("aut-fu-tpl-add", aidx), label, false, p).when(
                            !submitting,
                            |btn| {
                                btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                    if let Some(ed) = this.state.automations.editor.as_mut()
                                        && let Err(err) = ed.add_follow_up_template(&tid, &tname)
                                    {
                                        ed.error = Some(err);
                                    }
                                    cx.notify();
                                }))
                            },
                        ),
                    );
                }
                tpl_block = tpl_block.child(picker);
            }
        }
        section = section.child(tpl_block);

        // Reuse the full workflow step editor for custom follow-up steps.
        section = section.child(self.render_workflow_step_editor_section(
            WorkflowStepEditorTarget::AutomationFollowUp,
            submitting,
            cx,
        ));

        if let Some(line) = preview {
            section = section.child(
                div()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(gpui::Rgba {
                        a: 0.42,
                        ..crate::theme::status_ink_for_hex(0x1e3a8a, p)
                    })
                    .bg(crate::theme::status_tint_for_hex(0x0b1526, 0.16, p))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                    .child(line),
            );
        }

        section
    }

    /// Renders the weekday toggle chips (CN, T2..T7) for Weekly schedules.
    fn render_automation_weekday_chips(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let mut chips = div().flex().flex_wrap().items_center().gap(px(6.0));
        for (didx, label) in WEEKDAY_CHIP_LABELS.iter().enumerate() {
            let day_val = didx as u8;
            let picked = self
                .state
                .automations
                .editor
                .as_ref()
                .is_some_and(|ed| ed.weekdays.contains(&day_val));
            chips = chips.child(
                automation_chip_button(("aut-weekday", didx), *label, picked, p).on_click(
                    cx.listener(move |this, _event, _window, cx| {
                        if let Some(ed) = this.state.automations.editor.as_mut() {
                            ed.toggle_weekday(day_val);
                            cx.notify();
                        }
                    }),
                ),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .child("Chạy vào các thứ"),
            )
            .child(chips)
    }

    /// Renders the project/workspace chip picker for Session-New and Workflow actions.
    fn render_automation_project_picker(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let projects = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| ed.projects.clone())
            .unwrap_or_default();
        let selected_ws = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| ed.workspace_path.clone())
            .unwrap_or_default();
        let selected_norm = normalize_project_path_for_compare(&selected_ws);

        let mut chips = div().flex().flex_wrap().items_center().gap(px(6.0));
        if projects.is_empty() {
            chips = chips.child(
                div()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child("Chưa có thư mục dự án khả dụng."),
            );
        } else {
            for (pidx, proj) in projects.iter().enumerate() {
                let picked = !selected_norm.is_empty()
                    && normalize_project_path_for_compare(&proj.path) == selected_norm;
                let proj_name = if proj.name.trim().is_empty() {
                    project_name_from_path(&proj.path)
                } else {
                    proj.name.clone()
                };
                let name = proj_name.clone();
                let path = proj.path.clone();
                let node_id = proj.node_id.clone();
                chips = chips.child(
                    automation_chip_button(("aut-pick-proj", pidx), proj_name, picked, p).on_click(
                        cx.listener(move |this, _event, _window, cx| {
                            if let Some(ed) = this.state.automations.editor.as_mut() {
                                ed.project_name = name.clone();
                                ed.workspace_path = path.clone();
                                ed.node_id = node_id.clone();
                                // Group belongs to the previous project — clear it.
                                ed.group_id.clear();
                                ed.group_name.clear();
                                cx.notify();
                            }
                        }),
                    ),
                );
            }
        }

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
            .child(chips)
            .when(!selected_ws.trim().is_empty(), |el| {
                el.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(selected_ws.clone()),
                )
            })
    }

    /// Renders the optional session-group chip picker scoped to the selected project.
    fn render_automation_group_picker(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let (groups, selected_project_id) = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| {
                let project_id = ed
                    .projects
                    .iter()
                    .find(|proj| {
                        normalize_project_path_for_compare(&proj.path)
                            == normalize_project_path_for_compare(&ed.workspace_path)
                    })
                    .map(|proj| proj.id.clone())
                    .unwrap_or_default();
                (ed.groups.clone(), project_id)
            })
            .unwrap_or_default();
        let filtered: Vec<_> = groups
            .iter()
            .filter(|g| selected_project_id.is_empty() || g.project_id == selected_project_id)
            .collect();

        let mut chips = div().flex().flex_wrap().items_center().gap(px(6.0)).child(
            header_button(
                "aut-group-none",
                "Không nhóm",
                self.state
                    .automations
                    .editor
                    .as_ref()
                    .is_none_or(|ed| ed.group_id.trim().is_empty()),
                p,
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                if let Some(ed) = this.state.automations.editor.as_mut() {
                    ed.group_id.clear();
                    ed.group_name.clear();
                    cx.notify();
                }
            })),
        );
        for (gidx, group) in filtered.iter().enumerate() {
            let picked = self
                .state
                .automations
                .editor
                .as_ref()
                .is_some_and(|ed| ed.group_id == group.id);
            let gid = group.id.clone();
            let gname = group.name.clone();
            chips = chips.child(
                automation_chip_button(("aut-pick-group", gidx), group.name.clone(), picked, p)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if let Some(ed) = this.state.automations.editor.as_mut() {
                            ed.group_id = gid.clone();
                            ed.group_name = gname.clone();
                            cx.notify();
                        }
                    })),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .child("Nhóm phiên (tùy chọn)"),
            )
            .child(chips)
    }

    /// Renders the existing-session picker for `Session (Existing)` actions.
    fn render_automation_session_picker(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let editor_ws = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| ed.workspace_path.clone())
            .unwrap_or_default();
        let ws_norm = normalize_project_path_for_compare(&editor_ws);
        let sessions: Vec<_> = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| {
                ed.sessions
                    .iter()
                    .filter(|sess| {
                        ws_norm.is_empty()
                            || normalize_project_path_for_compare(&sess.workspace_path) == ws_norm
                    })
                    .collect()
            })
            .unwrap_or_default();
        let selected_id = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| ed.session_id.clone())
            .unwrap_or_default();

        let mut chips = div().flex().flex_wrap().items_center().gap(px(6.0));
        if sessions.is_empty() {
            chips = chips.child(
                div()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child("Không có phiên Antigravity nào phù hợp."),
            );
        } else {
            for (sidx, sess) in sessions.iter().take(24).enumerate() {
                let picked = selected_id == sess.id;
                let title = if sess.title.trim().is_empty() {
                    sess.id.clone()
                } else {
                    sess.title.clone()
                };
                let label = format!(
                    "{} · {}",
                    truncate_chars(&title, 26),
                    sess.project_name.trim()
                );
                let sid = sess.id.clone();
                chips = chips.child(
                    workflow_action_button(
                        ("aut-pick-session", sidx),
                        label,
                        if picked { 0x2563eb } else { 0x27272a },
                        if picked { 0x1d4ed8 } else { 0x3f3f46 },
                        if picked { 0xffffff } else { 0xd4d4d8 },
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if let Some(ed) = this.state.automations.editor.as_mut() {
                            ed.session_id = sid.clone();
                            cx.notify();
                        }
                    })),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .child("Phiên đích *"),
            )
            .child(chips)
    }

    /// Renders the workflow-template chip picker for `Workflow` actions.
    fn render_automation_template_picker(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let templates = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| ed.templates.clone())
            .unwrap_or_default();
        let selected_id = self
            .state
            .automations
            .editor
            .as_ref()
            .map(|ed| ed.template_id.clone())
            .unwrap_or_default();

        let mut chips = div().flex().flex_wrap().items_center().gap(px(6.0));
        if templates.is_empty() {
            chips = chips.child(
                div()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child("Chưa có workflow template nào — hãy tạo Template trước."),
            );
        } else {
            for (tidx, tpl) in templates.iter().enumerate() {
                let picked = selected_id == tpl.id;
                let tid = tpl.id.clone();
                let tname = tpl.name.clone();
                chips = chips.child(
                    automation_chip_button(("aut-pick-tpl", tidx), tpl.name.clone(), picked, p)
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            if let Some(ed) = this.state.automations.editor.as_mut() {
                                ed.template_id = tid.clone();
                                ed.template_name = tname.clone();
                                cx.notify();
                            }
                        })),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .child("Workflow Template *"),
            )
            .child(chips)
    }

    /// Renders the inline delete-confirmation modal for a scheduled job.
    pub(crate) fn render_automation_delete_confirm_modal(
        &self,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let (job_id, job_name) = self
            .state
            .automations
            .confirm_delete_job
            .clone()
            .unwrap_or_default();
        let deleting = self.state.automations.deleting_job_id.is_some();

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
                    .child("Xóa lịch tự động?"),
            )
            .child(
                div()
                    .id("aut-del-modal-close")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_muted)
                    .when(!deleting, |el| {
                        el.on_click(cx.listener(|this, _event, window, cx| {
                            this.close_active_modal(window, cx);
                        }))
                    })
                    .child("✕"),
            );

        let body = div()
            .id("aut-del-modal-body")
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .child(format!(
                        "Lịch “{job_name}” sẽ bị xóa vĩnh viễn. Các lần chạy đã ghi nhận vẫn được giữ lại trong lịch sử."
                    )),
            );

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
                    "aut-del-cancel-btn",
                    "Hủy",
                    0x27272a,
                    0x3f3f46,
                    0xe4e4e7,
                    deleting,
                    p,
                )
                .when(!deleting, |btn| {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.close_active_modal(window, cx);
                    }))
                }),
            )
            .child(
                workflow_action_button(
                    "aut-del-confirm-btn",
                    if deleting {
                        "Đang xóa..."
                    } else {
                        "Xóa lịch"
                    },
                    0xdc2626,
                    0xb91c1c,
                    0xffffff,
                    deleting,
                    p,
                )
                .when(!deleting && !job_id.is_empty(), |btn| {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.handle_automation_confirm_delete(window, cx);
                    }))
                }),
            );

        div()
            .id("automation-delete-confirm-modal")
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
