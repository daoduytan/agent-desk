//! Pure, GPU-free state and editor logic for the Desktop **Schedules** tab
//! (Stage 4D-1 scheduled automations).
//!
//! Everything in this module is plain Rust: no `gpui` types, no OS clock reads —
//! all time math goes through [`LocalCalendar`] so unit tests stay deterministic.

use std::collections::HashSet;

use agent_desk_core::automation::{
    AutomationAction, AutomationActionKind, AutomationJob, AutomationJobInput, AutomationJobPatch,
    AutomationRun, AutomationRunStatus, AutomationSchedule, AutomationScheduleKind,
    AutomationSessionMode, AutomationTriggerKind, AutomationTriggerSource, LocalCalendar,
    MAX_AUTOMATION_INTERVAL_MINUTES, MAX_AUTOMATION_NAME_CHARS, next_occurrence,
    normalize_automation_action, normalize_automation_schedule, parse_skip_date, parse_time_of_day,
};
use agent_desk_core::models::{AgentType, Project, Session, SessionGroup};
use agent_desk_core::workflow::{WorkflowStepSpec, WorkflowTemplate};

/// Editable field inside [`AutomationJobEditorState`] used for GPUI focus routing
/// (IME-safe keyboard navigation is wired by the view layer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AutomationEditorField {
    #[default]
    Name,
    OnceDateTime,
    TimeOfDay,
    DaysOfMonth,
    IntervalMinutes,
    Prompt,
    InputTitle,
    InputDescription,
}

/// Pure draft state for creating or editing a scheduled [`AutomationJob`].
///
/// Advanced fields that the 4D-1 core form cannot edit (`timesOfDay` extras,
/// `runAts` extras, `skipWeekdays`, `skipDates`, `followUpTemplateIds`,
/// `followUpTemplateNames`, `followUpSteps`) are captured into `preserved_*`
/// fields by [`AutomationJobEditorState::from_existing`] and re-injected by
/// [`AutomationJobEditorState::build_schedule`] /
/// [`AutomationJobEditorState::build_action`] so saving never wipes them.
#[derive(Debug, Clone)]
pub struct AutomationJobEditorState {
    pub editing_job_id: Option<String>,
    pub name: String,
    pub enabled: bool,
    pub auto_approve: bool,
    pub title_timestamp: bool,
    pub schedule_kind: AutomationScheduleKind,
    /// `"YYYY-MM-DD HH:MM"` local wall-clock input for `Once` schedules.
    pub once_datetime_input: String,
    /// `"HH:MM"` primary slot for `Daily`/`Weekly`/`Monthly` schedules.
    pub time_of_day_input: String,
    /// Selected weekdays `0=Sun..=6=Sat` for `Weekly` schedules.
    pub weekdays: Vec<u8>,
    /// Comma separated days of month (e.g. `"1, 15"`) for `Monthly` schedules.
    pub days_of_month_input: String,
    /// Whole minutes for `Interval` schedules.
    pub interval_minutes_input: String,

    // -- Action (Session / Workflow) -------------------------------------
    pub action_kind: AutomationActionKind,
    pub session_mode: AutomationSessionMode,
    pub agent_type: Option<AgentType>,
    pub workspace_path: String,
    pub project_name: String,
    pub node_id: String,
    pub group_id: String,
    pub group_name: String,
    pub session_id: String,
    pub prompt: String,
    pub template_id: String,
    pub template_name: String,
    pub input_title: String,
    pub input_description: String,

    // -- Preserved advanced fields (read-only in the 4D-1 form) -----------
    pub preserved_extra_times: Vec<String>,
    pub preserved_extra_run_ats: Vec<i64>,
    pub preserved_skip_weekdays: Vec<u8>,
    pub preserved_skip_dates: Vec<String>,
    pub preserved_follow_up_template_ids: Vec<String>,
    pub preserved_follow_up_template_names: Vec<String>,
    pub preserved_follow_up_steps: Vec<WorkflowStepSpec>,

    /// Schedule kind captured at `from_existing` time; preserved schedule
    /// extras are only merged back when the kind is unchanged.
    original_schedule_kind: Option<AutomationScheduleKind>,

    /// Currently focused editor field for keyboard/IME routing.
    pub focused_field: Option<AutomationEditorField>,

    /// `true` while a create/update submit is in flight on the background executor.
    pub submitting: bool,
    /// Last validation or engine error surfaced inside the editor modal.
    pub error: Option<String>,

    // -- Picker options populated by the view layer ------------------------
    pub projects: Vec<Project>,
    pub templates: Vec<WorkflowTemplate>,
    pub groups: Vec<SessionGroup>,
    pub sessions: Vec<Session>,
}

impl AutomationJobEditorState {
    /// Creates a blank create-form draft, defaulting `Once` to `now + 1 hour`
    /// rendered in the provided local calendar.
    pub fn new_create(
        projects: &[Project],
        templates: &[WorkflowTemplate],
        now_ms: i64,
        calendar: &dyn LocalCalendar,
    ) -> Self {
        let mut ed = Self::blank();
        ed.once_datetime_input = format_local_naive(now_ms.saturating_add(3_600_000), calendar);
        ed.set_picker_options(projects, templates, &[], &[]);
        ed
    }

    /// Creates an edit-form draft from a persisted [`AutomationJob`], capturing
    /// every advanced field the core form does not expose into `preserved_*`.
    pub fn from_existing(job: &AutomationJob, calendar: &dyn LocalCalendar) -> Self {
        let mut ed = Self::blank();
        ed.editing_job_id = Some(job.id.clone());
        ed.name = job.name.clone();
        ed.enabled = job.enabled;
        ed.auto_approve = job.auto_approve;
        ed.title_timestamp = job.title_timestamp.unwrap_or(true);
        ed.original_schedule_kind = Some(job.schedule.kind);
        ed.schedule_kind = job.schedule.kind;

        let sc = &job.schedule;
        match sc.kind {
            AutomationScheduleKind::Once => {
                let primary = sc.run_ats_ms.first().copied().or(sc.run_at_ms);
                ed.once_datetime_input = primary
                    .map(|ms| format_local_naive(ms, calendar))
                    .unwrap_or_default();
                ed.preserved_extra_run_ats = sc.run_ats_ms.iter().skip(1).copied().collect();
            }
            AutomationScheduleKind::Daily
            | AutomationScheduleKind::Weekly
            | AutomationScheduleKind::Monthly => {
                let times = effective_times_of_day(sc);
                ed.time_of_day_input = times
                    .first()
                    .cloned()
                    .unwrap_or_else(|| sc.time_of_day.clone());
                ed.preserved_extra_times = times.iter().skip(1).cloned().collect();
                if sc.kind == AutomationScheduleKind::Weekly {
                    ed.weekdays = sc.weekdays.clone();
                }
                if sc.kind == AutomationScheduleKind::Monthly {
                    ed.days_of_month_input = sc
                        .days_of_month
                        .iter()
                        .map(u8::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                }
            }
            AutomationScheduleKind::Interval => {
                ed.interval_minutes_input = sc.interval_minutes.to_string();
            }
        }
        // `skipWeekdays` is only meaningful for Daily/Monthly/Interval and
        // `skipDates` for every kind except `Once` (mirrors core normalization).
        if matches!(
            sc.kind,
            AutomationScheduleKind::Daily
                | AutomationScheduleKind::Monthly
                | AutomationScheduleKind::Interval
        ) {
            ed.preserved_skip_weekdays = sc.skip_weekdays.clone();
        }
        if sc.kind != AutomationScheduleKind::Once {
            ed.preserved_skip_dates = sc.skip_dates.clone();
        }

        let act = &job.action;
        ed.action_kind = act.kind;
        ed.session_mode = act.session_mode.unwrap_or(AutomationSessionMode::New);
        ed.agent_type = act.agent_type.clone();
        ed.workspace_path = act.workspace_path.clone();
        ed.project_name = act.project_name.clone();
        ed.node_id = act.node_id.clone();
        ed.group_id = act.group_id.clone();
        ed.group_name = act.group_name.clone();
        ed.session_id = act.session_id.clone();
        ed.prompt = act.prompt.clone();
        ed.template_id = act.template_id.clone();
        ed.template_name = act.template_name.clone();
        ed.input_title = act.input_title.clone();
        ed.input_description = act.input_description.clone();
        ed.preserved_follow_up_template_ids = act.follow_up_template_ids.clone();
        ed.preserved_follow_up_template_names = act.follow_up_template_names.clone();
        ed.preserved_follow_up_steps = act.follow_up_steps.clone();
        ed
    }

    /// Replaces the picker option lists used by the modal (projects, workflow
    /// templates, session groups, and sessions for `Existing` mode).
    pub fn set_picker_options(
        &mut self,
        projects: &[Project],
        templates: &[WorkflowTemplate],
        groups: &[SessionGroup],
        sessions: &[Session],
    ) {
        self.projects = projects.to_vec();
        self.templates = templates.to_vec();
        self.groups = groups.to_vec();
        self.sessions = sessions.to_vec();
    }

    /// Toggles weekday `day` (`0=Sun..=6=Sat`) in the Weekly chip selection.
    pub fn toggle_weekday(&mut self, day: u8) {
        if day > 6 {
            return;
        }
        if let Some(pos) = self.weekdays.iter().position(|d| *d == day) {
            self.weekdays.remove(pos);
        } else {
            self.weekdays.push(day);
            self.weekdays.sort_unstable();
        }
    }

    /// Builds a normalized [`AutomationSchedule`] from the draft, merging
    /// preserved advanced schedule fields when the kind is unchanged.
    pub fn build_schedule(
        &self,
        calendar: &dyn LocalCalendar,
    ) -> Result<AutomationSchedule, String> {
        let merge_preserved = self.original_schedule_kind == Some(self.schedule_kind);
        let mut sc = AutomationSchedule {
            kind: self.schedule_kind,
            ..Default::default()
        };
        match self.schedule_kind {
            AutomationScheduleKind::Once => {
                let (year, month, day, hour, minute) =
                    parse_once_datetime_input(&self.once_datetime_input)?;
                let ms = calendar
                    .local_to_utc_ms(year, month, day, hour, minute, 0)
                    .ok_or_else(|| ERR_ONCE_TO_UTC.to_string())?;
                let mut run_ats = vec![ms];
                if merge_preserved {
                    run_ats.extend(self.preserved_extra_run_ats.iter().copied());
                }
                sc.run_ats_ms = run_ats;
            }
            AutomationScheduleKind::Daily
            | AutomationScheduleKind::Weekly
            | AutomationScheduleKind::Monthly => {
                let primary = self.time_of_day_input.trim().to_string();
                parse_time_of_day(&primary).map_err(|_| ERR_TIME_OF_DAY_FORMAT.to_string())?;
                let mut times = vec![primary];
                if merge_preserved {
                    times.extend(self.preserved_extra_times.iter().cloned());
                }
                sc.time_of_day = times.first().cloned().unwrap_or_default();
                sc.times_of_day = times;
                match self.schedule_kind {
                    AutomationScheduleKind::Weekly => {
                        sc.weekdays = self.weekdays.clone();
                    }
                    AutomationScheduleKind::Monthly => {
                        sc.days_of_month = parse_days_of_month_input(&self.days_of_month_input)?;
                    }
                    _ => {}
                }
            }
            AutomationScheduleKind::Interval => {
                sc.interval_minutes = parse_interval_minutes_input(&self.interval_minutes_input)?;
            }
        }
        if merge_preserved {
            sc.skip_weekdays = self.preserved_skip_weekdays.clone();
            sc.skip_dates = self.preserved_skip_dates.clone();
        }
        normalize_automation_schedule(sc).map_err(|err| err.to_string())
    }

    /// Builds a normalized [`AutomationAction`] from the draft, always carrying
    /// over the preserved follow-up templates/steps.
    pub fn build_action(&self) -> Result<AutomationAction, String> {
        let act = AutomationAction {
            kind: self.action_kind,
            workspace_path: self.workspace_path.trim().to_string(),
            project_name: self.project_name.trim().to_string(),
            node_id: self.node_id.trim().to_string(),
            agent_type: self.agent_type.clone(),
            session_mode: Some(self.session_mode),
            session_id: self.session_id.trim().to_string(),
            prompt: self.prompt.clone(),
            template_id: self.template_id.trim().to_string(),
            template_name: self.template_name.trim().to_string(),
            input_title: self.input_title.trim().to_string(),
            input_description: self.input_description.trim().to_string(),
            group_id: self.group_id.trim().to_string(),
            group_name: self.group_name.trim().to_string(),
            follow_up_template_ids: self.preserved_follow_up_template_ids.clone(),
            follow_up_template_names: self.preserved_follow_up_template_names.clone(),
            follow_up_steps: self.preserved_follow_up_steps.clone(),
        };
        normalize_automation_action(act, true).map_err(|err| err.to_string())
    }

    /// Validates the draft and builds an [`AutomationJobInput`] for job creation.
    pub fn build_create_input(
        &self,
        calendar: &dyn LocalCalendar,
    ) -> Result<AutomationJobInput, String> {
        let name = self.validate_name()?;
        Ok(AutomationJobInput {
            name,
            enabled: self.enabled,
            auto_approve: self.auto_approve,
            title_timestamp: Some(self.title_timestamp),
            trigger_kind: AutomationTriggerKind::Schedule,
            schedule: self.build_schedule(calendar)?,
            action: self.build_action()?,
        })
    }

    /// Validates the draft and builds an [`AutomationJobPatch`] for job updates.
    ///
    /// Review Focus #3: advanced fields the 4D-1 form cannot edit are preserved
    /// inside the patched schedule/action via the `preserved_*` merge, so a
    /// basic edit never wipes `timesOfDay`/`runAts` extras, skip rules, or
    /// follow-up chains.
    pub fn build_update_patch(
        &self,
        calendar: &dyn LocalCalendar,
    ) -> Result<AutomationJobPatch, String> {
        if self
            .editing_job_id
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
        {
            return Err("Chưa chọn lịch cần chỉnh sửa.".to_string());
        }
        let name = self.validate_name()?;
        Ok(AutomationJobPatch {
            name: Some(name),
            enabled: Some(self.enabled),
            auto_approve: Some(self.auto_approve),
            title_timestamp: Some(self.title_timestamp),
            schedule: Some(self.build_schedule(calendar)?),
            action: Some(self.build_action()?),
        })
    }

    /// Computes a live "next run" preview label using the core scheduler.
    pub fn preview_next_run_label(
        &self,
        now_ms: i64,
        calendar: &dyn LocalCalendar,
    ) -> Result<String, String> {
        let sc = self.build_schedule(calendar)?;
        match next_occurrence(&sc, now_ms, calendar) {
            Ok(Some(ms)) => Ok(format!(
                "Lần chạy kế tiếp: {}",
                format_local_datetime_short(ms, calendar)
            )),
            Ok(None) => Ok("Lịch một lần đã hết hạn — không còn lần chạy nào.".to_string()),
            Err(err) => Err(err.to_string()),
        }
    }

    /// Returns a Vietnamese read-only summary of preserved advanced settings,
    /// or `None` when the edited job has none.
    pub fn preserved_advanced_summary(&self) -> Option<String> {
        let merge_schedule = self.original_schedule_kind == Some(self.schedule_kind);
        let mut parts: Vec<String> = Vec::new();
        if merge_schedule {
            let extra_times = self.preserved_extra_times.len();
            if extra_times > 0 {
                parts.push(format!("+{extra_times} khung giờ"));
            }
            let extra_run_ats = self.preserved_extra_run_ats.len();
            if extra_run_ats > 0 {
                parts.push(format!("+{extra_run_ats} mốc giờ"));
            }
            let skipped = self
                .preserved_skip_weekdays
                .len()
                .saturating_add(self.preserved_skip_dates.len());
            if skipped > 0 {
                parts.push(format!("bỏ qua {skipped} ngày"));
            }
        }
        let follow_up_templates = self.preserved_follow_up_template_ids.len();
        if follow_up_templates > 0 {
            parts.push(format!("{follow_up_templates} template tiếp nối"));
        }
        let follow_up_steps = self.preserved_follow_up_steps.len();
        if follow_up_steps > 0 {
            parts.push(format!("{follow_up_steps} bước tiếp nối"));
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("Giữ nguyên cài đặt nâng cao: {}", parts.join(", ")))
        }
    }

    fn validate_name(&self) -> Result<String, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("Tên lịch không được để trống.".to_string());
        }
        if name.chars().count() > MAX_AUTOMATION_NAME_CHARS {
            return Err(format!(
                "Tên lịch tối đa {MAX_AUTOMATION_NAME_CHARS} ký tự."
            ));
        }
        Ok(name.to_string())
    }

    fn blank() -> Self {
        Self {
            editing_job_id: None,
            name: String::new(),
            enabled: true,
            auto_approve: false,
            title_timestamp: true,
            schedule_kind: AutomationScheduleKind::Once,
            once_datetime_input: String::new(),
            time_of_day_input: "09:00".to_string(),
            weekdays: Vec::new(),
            days_of_month_input: "1".to_string(),
            interval_minutes_input: "60".to_string(),
            action_kind: AutomationActionKind::Session,
            session_mode: AutomationSessionMode::New,
            agent_type: None,
            workspace_path: String::new(),
            project_name: String::new(),
            node_id: String::new(),
            group_id: String::new(),
            group_name: String::new(),
            session_id: String::new(),
            prompt: String::new(),
            template_id: String::new(),
            template_name: String::new(),
            input_title: String::new(),
            input_description: String::new(),
            preserved_extra_times: Vec::new(),
            preserved_extra_run_ats: Vec::new(),
            preserved_skip_weekdays: Vec::new(),
            preserved_skip_dates: Vec::new(),
            preserved_follow_up_template_ids: Vec::new(),
            preserved_follow_up_template_names: Vec::new(),
            preserved_follow_up_steps: Vec::new(),
            original_schedule_kind: None,
            focused_field: None,
            submitting: false,
            error: None,
            projects: Vec::new(),
            templates: Vec::new(),
            groups: Vec::new(),
            sessions: Vec::new(),
        }
    }
}

/// Pure, GPU-free UI state for the Desktop Schedules tab.
#[derive(Debug, Clone, Default)]
pub struct AutomationUiState {
    pub jobs: Vec<AutomationJob>,
    pub runs: Vec<AutomationRun>,
    pub engine_available: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub expanded_history_ids: HashSet<String>,
    pub toggling_job_id: Option<String>,
    pub running_job_id: Option<String>,
    /// Job id with a delete request in flight (drives the confirm modal spinner).
    pub deleting_job_id: Option<String>,
    pub editor: Option<AutomationJobEditorState>,
    /// `(job_id, job_name)` pending inline delete confirmation.
    pub confirm_delete_job: Option<(String, String)>,
}

impl AutomationUiState {
    /// Number of enabled automation jobs (drives the tab badge & Keep-Awake banner).
    pub fn enabled_count(&self) -> usize {
        self.jobs.iter().filter(|job| job.enabled).count()
    }

    /// `true` when at least one job is enabled — shows the Keep-Awake banner
    /// while Keep-Awake itself is off.
    pub fn has_enabled_jobs(&self) -> bool {
        self.enabled_count() > 0
    }

    /// Returns all cached runs belonging to `job_id`, preserving stored order
    /// (newest first, as produced by the engine/store layer).
    pub fn runs_for_job(&self, job_id: &str) -> Vec<&AutomationRun> {
        let key = job_id.trim();
        self.runs.iter().filter(|run| run.job_id == key).collect()
    }

    /// Toggles the expanded run-history section for `job_id`.
    pub fn toggle_history(&mut self, job_id: &str) {
        let key = job_id.trim();
        if key.is_empty() {
            return;
        }
        if !self.expanded_history_ids.remove(key) {
            self.expanded_history_ids.insert(key.to_string());
        }
    }

    /// Jobs sorted for display: enabled first, then name ascending (case-insensitive).
    pub fn sorted_jobs(&self) -> Vec<&AutomationJob> {
        let mut jobs: Vec<&AutomationJob> = self.jobs.iter().collect();
        jobs.sort_by(|a, b| {
            b.enabled
                .cmp(&a.enabled)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        jobs
    }
}

/// Maximum number of run-history rows rendered per job card.
pub const AUTOMATION_HISTORY_PREVIEW_LIMIT: usize = 10;

/// Synchronizes [`AutomationUiState::engine_available`] with embedded server availability.
///
/// Mirrors `apply_workflow_engine_availability`: when the engine disappears, any open
/// editor modal, delete confirmation, and in-flight job markers are cleared so stale
/// state cannot submit against a dead engine.
pub fn apply_automation_engine_availability(ui: &mut AutomationUiState, has_engine: bool) {
    ui.engine_available = has_engine;
    if !has_engine {
        ui.editor = None;
        ui.confirm_delete_job = None;
        ui.toggling_job_id = None;
        ui.running_job_id = None;
        ui.deleting_job_id = None;
    }
}

/// Formats a clear Vietnamese error listing the enabled automation jobs that block
/// deleting `session_id` (mirrors the server's `session_in_automation` 409).
pub fn automation_session_delete_guard_message(job_names: &[String]) -> String {
    let names: Vec<&str> = job_names
        .iter()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .collect();
    if names.is_empty() {
        return "Phiên đang gắn với lịch tự động đang bật — hãy tắt hoặc xóa lịch trước."
            .to_string();
    }
    format!(
        "Phiên đang gắn với {} lịch tự động đang bật ({}). Hãy tắt hoặc xóa các lịch này trước khi xóa phiên.",
        names.len(),
        names.join(", ")
    )
}

/// Vietnamese label for an [`AutomationRunStatus`] pill.
pub fn automation_run_status_label(status: AutomationRunStatus) -> &'static str {
    match status {
        AutomationRunStatus::Dispatching => "Đang xử lý",
        AutomationRunStatus::Triggered => "Đã chạy",
        AutomationRunStatus::Skipped => "Đã bỏ qua",
        AutomationRunStatus::Failed => "Thất bại",
    }
}

/// Vietnamese label for an [`AutomationTriggerSource`] (schedule vs manual Run Now).
pub fn automation_trigger_source_label(source: AutomationTriggerSource) -> &'static str {
    match source {
        AutomationTriggerSource::Schedule => "Định kỳ",
        AutomationTriggerSource::Manual => "Thủ công",
    }
}

/// "Chạy tới DD/MM HH:MM" label for an enabled job card, or a paused/empty-state label.
pub fn automation_next_run_label(job: &AutomationJob, calendar: &dyn LocalCalendar) -> String {
    if !job.enabled {
        return "Đã tắt — lịch tạm dừng.".to_string();
    }
    if let Some(ms) = job.next_run_at_ms.filter(|ms| *ms > 0) {
        return format!("Chạy tới {}", format_local_datetime_short(ms, calendar));
    }
    "Không có lịch chạy".to_string()
}

/// One-line action target summary for a job card, e.g. `"Phiên mới"`,
/// `"Phiên có sẵn"`, or `"Workflow: <template name>"`.
pub fn automation_action_summary(job: &AutomationJob) -> String {
    let act = &job.action;
    match act.kind {
        AutomationActionKind::Workflow => {
            let name = act.template_name.trim();
            let id = act.template_id.trim();
            if !name.is_empty() {
                format!("Workflow: {name}")
            } else if !id.is_empty() {
                format!("Workflow: {id}")
            } else {
                "Workflow".to_string()
            }
        }
        AutomationActionKind::Session => {
            match act.session_mode.unwrap_or(AutomationSessionMode::New) {
                AutomationSessionMode::Existing => "Phiên có sẵn".to_string(),
                AutomationSessionMode::New => "Phiên mới".to_string(),
            }
        }
    }
}

/// Effective `timesOfDay` list: prefers the multi-slot array, falls back to the
/// singular `timeOfDay` field.
fn effective_times_of_day(sc: &AutomationSchedule) -> Vec<String> {
    if !sc.times_of_day.is_empty() {
        return sc.times_of_day.clone();
    }
    let single = sc.time_of_day.trim();
    if single.is_empty() {
        Vec::new()
    } else {
        vec![single.to_string()]
    }
}

/// Parses `"YYYY-MM-DD HH:MM"` local input into `(year, month, day, hour, minute)`.
fn parse_once_datetime_input(raw: &str) -> Result<(i32, u8, u8, u8, u8), String> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let valid_shape = bytes.len() == 16
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b' '
        && bytes[13] == b':'
        && trimmed.is_ascii();
    if !valid_shape {
        return Err(ERR_ONCE_DATETIME_FORMAT.to_string());
    }
    let date_key =
        parse_skip_date(&trimmed[..10]).map_err(|_| ERR_ONCE_DATETIME_FORMAT.to_string())?;
    let (year, month, day) = {
        let mut parts = date_key.split('-');
        let y = parts
            .next()
            .and_then(|p| p.parse::<i32>().ok())
            .unwrap_or_default();
        let m = parts
            .next()
            .and_then(|p| p.parse::<u8>().ok())
            .unwrap_or_default();
        let d = parts
            .next()
            .and_then(|p| p.parse::<u8>().ok())
            .unwrap_or_default();
        (y, m, d)
    };
    let (hour, minute) =
        parse_time_of_day(&trimmed[11..16]).map_err(|_| ERR_TIME_OF_DAY_FORMAT.to_string())?;
    Ok((year, month, day, hour, minute))
}

/// Parses a comma separated days-of-month input like `"1, 15"` into `1..=31`.
fn parse_days_of_month_input(raw: &str) -> Result<Vec<u8>, String> {
    let mut days = Vec::new();
    for token in raw.split(',') {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            continue;
        }
        let day = trimmed
            .parse::<u8>()
            .map_err(|_| ERR_DAYS_OF_MONTH_INVALID.to_string())?;
        if !(1..=31).contains(&day) {
            return Err(ERR_DAYS_OF_MONTH_INVALID.to_string());
        }
        days.push(day);
    }
    if days.is_empty() {
        return Err(ERR_DAYS_OF_MONTH_EMPTY.to_string());
    }
    Ok(days)
}

/// Parses a whole-minutes interval input within `1..=MAX_AUTOMATION_INTERVAL_MINUTES`.
fn parse_interval_minutes_input(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    let minutes = trimmed.parse::<u32>().map_err(|_| interval_range_error())?;
    if minutes == 0 || minutes > MAX_AUTOMATION_INTERVAL_MINUTES {
        return Err(interval_range_error());
    }
    Ok(minutes)
}

/// Renders `utc_ms` as `"YYYY-MM-DD HH:MM"` in the given local calendar.
fn format_local_naive(utc_ms: i64, calendar: &dyn LocalCalendar) -> String {
    let l = calendar.utc_ms_to_local(utc_ms);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        l.year, l.month, l.day, l.hour, l.minute
    )
}

/// Renders `utc_ms` as a short local label `"DD/MM HH:MM"`.
pub fn format_local_datetime_short(utc_ms: i64, calendar: &dyn LocalCalendar) -> String {
    let l = calendar.utc_ms_to_local(utc_ms);
    format!("{:02}/{:02} {:02}:{:02}", l.day, l.month, l.hour, l.minute)
}

const WEEKDAY_SHORT_LABELS: [&str; 7] = ["CN", "T2", "T3", "T4", "T5", "T6", "T7"];

const ERR_ONCE_DATETIME_FORMAT: &str = "Ngày giờ chạy phải theo định dạng YYYY-MM-DD HH:MM.";
const ERR_TIME_OF_DAY_FORMAT: &str = "Giờ chạy phải theo định dạng HH:MM (00:00–23:59).";
const ERR_ONCE_TO_UTC: &str = "Không chuyển đổi được ngày giờ chạy sang UTC.";
const ERR_DAYS_OF_MONTH_INVALID: &str =
    "Ngày trong tháng không hợp lệ — nhập các số từ 1 đến 31, cách nhau bởi dấu phẩy.";
const ERR_DAYS_OF_MONTH_EMPTY: &str = "Ngày trong tháng không được để trống.";

fn interval_range_error() -> String {
    format!("Khoảng cách phải là số phút nguyên từ 1 đến {MAX_AUTOMATION_INTERVAL_MINUTES}.")
}

/// Vietnamese one-line summary of an [`AutomationSchedule`] for job cards and
/// the editor, e.g. `"Hàng ngày · 09:00"`, `"T2, T4, T6 · 08:30"`,
/// `"Mỗi 60 phút"`, `"Một lần · 18/12 14:00"`.
pub fn format_automation_schedule_summary(
    sc: &AutomationSchedule,
    calendar: &dyn LocalCalendar,
) -> String {
    let times = effective_times_of_day(sc);
    let time_text = times.join(", ");
    let extra_times = times.len().saturating_sub(1);
    let mut suffix = String::new();
    if extra_times > 0 {
        suffix.push_str(&format!(" (+{extra_times} khung giờ)"));
    }
    if sc.kind != AutomationScheduleKind::Once {
        let skipped = sc.skip_weekdays.len().saturating_add(sc.skip_dates.len());
        if skipped > 0 {
            suffix.push_str(&format!(" (bỏ qua {skipped} ngày)"));
        }
    }
    match sc.kind {
        AutomationScheduleKind::Once => {
            let first = sc.run_ats_ms.first().copied().or(sc.run_at_ms);
            match first {
                Some(ms) => {
                    let extra = sc.run_ats_ms.len().saturating_sub(1);
                    let mut label =
                        format!("Một lần · {}", format_local_datetime_short(ms, calendar));
                    if extra > 0 {
                        label.push_str(&format!(" (+{extra} mốc)"));
                    }
                    label
                }
                None => "Một lần".to_string(),
            }
        }
        AutomationScheduleKind::Daily => {
            if time_text.is_empty() {
                format!("Hàng ngày{suffix}")
            } else {
                format!("Hàng ngày · {time_text}{suffix}")
            }
        }
        AutomationScheduleKind::Weekly => {
            // Monday-first ordering like the reference UI (CN stays last).
            let mut days: Vec<u8> = sc.weekdays.iter().copied().filter(|d| *d <= 6).collect();
            days.sort_by_key(|d| (*d + 6) % 7);
            days.dedup();
            let base = if days.is_empty() {
                "Hàng tuần".to_string()
            } else {
                let labels: Vec<&str> = days
                    .iter()
                    .filter_map(|d| WEEKDAY_SHORT_LABELS.get(usize::from(*d)).copied())
                    .collect();
                labels.join(", ")
            };
            if time_text.is_empty() {
                format!("{base}{suffix}")
            } else {
                format!("{base} · {time_text}{suffix}")
            }
        }
        AutomationScheduleKind::Monthly => {
            let mut days: Vec<u8> = sc
                .days_of_month
                .iter()
                .copied()
                .filter(|d| (1..=31).contains(d))
                .collect();
            days.sort_unstable();
            days.dedup();
            let base = if days.is_empty() {
                "Hàng tháng".to_string()
            } else {
                let days_label = days
                    .iter()
                    .map(u8::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("Hàng tháng (ngày {days_label})")
            };
            if time_text.is_empty() {
                format!("{base}{suffix}")
            } else {
                format!("{base} · {time_text}{suffix}")
            }
        }
        AutomationScheduleKind::Interval => {
            let mins = sc.interval_minutes;
            if mins == 0 {
                format!("Theo khoảng{suffix}")
            } else if mins.is_multiple_of(60) {
                format!("Mỗi {} giờ{suffix}", mins / 60)
            } else {
                format!("Mỗi {mins} phút{suffix}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::automation::{
        AutomationAction, AutomationActionKind, AutomationJob, AutomationRun, AutomationRunStatus,
        AutomationSchedule, AutomationScheduleKind, AutomationSessionMode, AutomationTriggerSource,
        FixedOffsetCalendar,
    };
    use agent_desk_core::workflow::{WorkflowStepKind, WorkflowStepSpec};

    fn test_calendar() -> FixedOffsetCalendar {
        FixedOffsetCalendar::new(7 * 3600)
    }

    fn local_ms(cal: &FixedOffsetCalendar, y: i32, m: u8, d: u8, h: u8, min: u8) -> i64 {
        cal.local_to_utc_ms(y, m, d, h, min, 0)
            .expect("local_to_utc_ms")
    }

    #[test]
    fn editor_builds_valid_create_inputs_for_all_five_schedule_kinds_and_both_actions() {
        let cal = test_calendar();
        let now = local_ms(&cal, 2026, 12, 17, 8, 0);
        let mut ed = AutomationJobEditorState::new_create(&[], &[], now, &cal);
        ed.name = "  Báo cáo sáng  ".to_string();
        ed.prompt = "Ping máy chủ".to_string();

        // Once — "YYYY-MM-DD HH:MM" local input -> epoch ms runAts.
        ed.schedule_kind = AutomationScheduleKind::Once;
        ed.once_datetime_input = "2026-12-25 09:30".to_string();
        let input = ed.build_create_input(&cal).expect("once create input");
        assert_eq!(input.name, "Báo cáo sáng");
        assert_eq!(input.schedule.kind, AutomationScheduleKind::Once);
        let expected_once = local_ms(&cal, 2026, 12, 25, 9, 30);
        assert_eq!(input.schedule.run_ats_ms, vec![expected_once]);
        assert_eq!(input.schedule.run_at_ms, Some(expected_once));
        assert_eq!(input.action.kind, AutomationActionKind::Session);
        assert_eq!(input.action.prompt, "Ping máy chủ");

        // Daily — single HH:MM slot.
        ed.schedule_kind = AutomationScheduleKind::Daily;
        ed.time_of_day_input = "08:00".to_string();
        let input = ed.build_create_input(&cal).expect("daily create input");
        assert_eq!(input.schedule.kind, AutomationScheduleKind::Daily);
        assert_eq!(input.schedule.time_of_day, "08:00");
        assert_eq!(input.schedule.times_of_day, vec!["08:00".to_string()]);

        // Weekly — weekday chip toggles stay sorted and deduplicated.
        ed.schedule_kind = AutomationScheduleKind::Weekly;
        ed.weekdays.clear();
        ed.toggle_weekday(5);
        ed.toggle_weekday(1);
        ed.toggle_weekday(3);
        ed.toggle_weekday(9); // out of range -> ignored
        assert_eq!(ed.weekdays, vec![1, 3, 5]);
        let input = ed.build_create_input(&cal).expect("weekly create input");
        assert_eq!(input.schedule.weekdays, vec![1, 3, 5]);

        // Monthly — comma separated days of month.
        ed.schedule_kind = AutomationScheduleKind::Monthly;
        ed.days_of_month_input = "1, 15, 1".to_string();
        let input = ed.build_create_input(&cal).expect("monthly create input");
        assert_eq!(input.schedule.days_of_month, vec![1, 15]);

        // Interval — whole minutes.
        ed.schedule_kind = AutomationScheduleKind::Interval;
        ed.interval_minutes_input = "90".to_string();
        let input = ed.build_create_input(&cal).expect("interval create input");
        assert_eq!(input.schedule.interval_minutes, 90);

        // Session action targeting an existing session.
        ed.schedule_kind = AutomationScheduleKind::Daily;
        ed.session_mode = AutomationSessionMode::Existing;
        ed.session_id = "sess-1".to_string();
        let input = ed.build_create_input(&cal).expect("existing session input");
        assert_eq!(
            input.action.session_mode,
            Some(AutomationSessionMode::Existing)
        );
        assert_eq!(input.action.session_id, "sess-1");

        // Workflow action.
        ed.action_kind = AutomationActionKind::Workflow;
        ed.template_id = "wft-1".to_string();
        ed.template_name = "Review".to_string();
        ed.input_title = "Tiêu đề".to_string();
        ed.input_description = "Mô tả".to_string();
        let input = ed.build_create_input(&cal).expect("workflow action input");
        assert_eq!(input.action.kind, AutomationActionKind::Workflow);
        assert_eq!(input.action.template_id, "wft-1");
        assert_eq!(input.action.input_title, "Tiêu đề");
        assert_eq!(input.action.input_description, "Mô tả");

        // Workflow action without a template id is rejected.
        ed.template_id = "   ".to_string();
        assert!(ed.build_create_input(&cal).is_err());
    }

    #[test]
    fn editor_preserves_advanced_fields_when_editing_legacy_job() {
        let cal = test_calendar();
        let checkpoint = WorkflowStepSpec {
            kind: WorkflowStepKind::Checkpoint,
            title: "Chờ duyệt".to_string(),
            ..Default::default()
        };
        let job = AutomationJob {
            id: "aut-legacy-1".to_string(),
            name: "Legacy daily".to_string(),
            enabled: true,
            schedule: AutomationSchedule {
                kind: AutomationScheduleKind::Daily,
                time_of_day: "09:00".to_string(),
                times_of_day: vec!["09:00".to_string(), "18:00".to_string()],
                skip_weekdays: vec![0, 6],
                skip_dates: vec!["2026-12-25".to_string()],
                ..Default::default()
            },
            action: AutomationAction {
                kind: AutomationActionKind::Session,
                session_mode: Some(AutomationSessionMode::New),
                prompt: "Do thing".to_string(),
                follow_up_template_ids: vec!["wft-1".to_string()],
                follow_up_template_names: vec!["Follow-up".to_string()],
                follow_up_steps: vec![checkpoint],
                ..Default::default()
            },
            ..Default::default()
        };

        let mut ed = AutomationJobEditorState::from_existing(&job, &cal);
        assert_eq!(ed.editing_job_id.as_deref(), Some("aut-legacy-1"));
        ed.name = "Renamed daily".to_string();
        ed.time_of_day_input = "10:00".to_string();

        let patch = ed.build_update_patch(&cal).expect("update patch");
        assert_eq!(patch.name.as_deref(), Some("Renamed daily"));

        let sc = patch.schedule.expect("schedule patch");
        assert_eq!(
            sc.times_of_day,
            vec!["10:00".to_string(), "18:00".to_string()],
            "primary slot replaced, secondary slot preserved"
        );
        assert_eq!(sc.skip_weekdays, vec![0, 6]);
        assert_eq!(sc.skip_dates, vec!["2026-12-25".to_string()]);

        let act = patch.action.expect("action patch");
        assert_eq!(act.follow_up_template_ids, vec!["wft-1".to_string()]);
        assert_eq!(act.follow_up_steps.len(), 1);
        assert!(ed.preserved_advanced_summary().is_some());
    }

    #[test]
    fn preview_next_run_label_computes_local_preview_and_surfaces_validation_errors() {
        let cal = test_calendar();
        // Monday 2026-12-21 07:00 at UTC+7.
        let now = local_ms(&cal, 2026, 12, 21, 7, 0);
        let mut ed = AutomationJobEditorState::new_create(&[], &[], now, &cal);
        ed.name = "n".to_string();
        ed.prompt = "p".to_string();
        ed.schedule_kind = AutomationScheduleKind::Daily;
        ed.time_of_day_input = "08:00".to_string();

        let label = ed.preview_next_run_label(now, &cal).expect("daily preview");
        assert!(
            label.contains("21/12 08:00"),
            "unexpected preview label: {label}"
        );

        // Invalid HH:MM surfaces a clear Vietnamese validation error.
        ed.time_of_day_input = "25:99".to_string();
        let err = ed
            .preview_next_run_label(now, &cal)
            .expect_err("invalid time must fail");
        assert!(err.contains("HH:MM"), "unexpected error: {err}");

        // Invalid days-of-month list also fails fast.
        ed.schedule_kind = AutomationScheduleKind::Monthly;
        ed.time_of_day_input = "08:00".to_string();
        ed.days_of_month_input = "32, abc".to_string();
        assert!(ed.preview_next_run_label(now, &cal).is_err());
    }

    #[test]
    fn schedule_summary_and_keep_awake_banner_helpers() {
        let cal = test_calendar();

        let daily = AutomationSchedule {
            kind: AutomationScheduleKind::Daily,
            time_of_day: "09:00".to_string(),
            times_of_day: vec!["09:00".to_string()],
            ..Default::default()
        };
        assert_eq!(
            format_automation_schedule_summary(&daily, &cal),
            "Hàng ngày · 09:00"
        );

        let weekly = AutomationSchedule {
            kind: AutomationScheduleKind::Weekly,
            time_of_day: "08:30".to_string(),
            times_of_day: vec!["08:30".to_string()],
            weekdays: vec![5, 1, 3],
            ..Default::default()
        };
        assert_eq!(
            format_automation_schedule_summary(&weekly, &cal),
            "T2, T4, T6 · 08:30"
        );

        let hourly = AutomationSchedule {
            kind: AutomationScheduleKind::Interval,
            interval_minutes: 60,
            ..Default::default()
        };
        assert_eq!(
            format_automation_schedule_summary(&hourly, &cal),
            "Mỗi 1 giờ"
        );
        let every_90 = AutomationSchedule {
            interval_minutes: 90,
            ..hourly.clone()
        };
        assert_eq!(
            format_automation_schedule_summary(&every_90, &cal),
            "Mỗi 90 phút"
        );

        let first_ms = local_ms(&cal, 2026, 12, 25, 9, 30);
        let once = AutomationSchedule {
            kind: AutomationScheduleKind::Once,
            run_at_ms: Some(first_ms),
            run_ats_ms: vec![first_ms, first_ms + 60_000],
            ..Default::default()
        };
        let once_label = format_automation_schedule_summary(&once, &cal);
        assert!(once_label.starts_with("Một lần · "), "{once_label}");
        assert!(once_label.contains("25/12 09:30"), "{once_label}");
        assert!(once_label.contains("+1"), "{once_label}");

        // Keep-Awake banner helpers on AutomationUiState.
        let mut ui = AutomationUiState::default();
        assert!(!ui.has_enabled_jobs());
        assert_eq!(ui.enabled_count(), 0);
        ui.jobs.push(AutomationJob {
            enabled: true,
            ..Default::default()
        });
        ui.jobs.push(AutomationJob {
            enabled: false,
            ..Default::default()
        });
        assert!(ui.has_enabled_jobs());
        assert_eq!(ui.enabled_count(), 1);

        ui.runs.push(AutomationRun {
            job_id: "aut-1".to_string(),
            ..Default::default()
        });
        ui.runs.push(AutomationRun {
            job_id: "aut-2".to_string(),
            ..Default::default()
        });
        assert_eq!(ui.runs_for_job("aut-1").len(), 1);
        assert_eq!(ui.runs_for_job("aut-2").len(), 1);

        ui.toggle_history("aut-1");
        assert!(ui.expanded_history_ids.contains("aut-1"));
        ui.toggle_history("aut-1");
        assert!(!ui.expanded_history_ids.contains("aut-1"));
    }

    #[test]
    fn apply_automation_engine_availability_marks_offline_and_closes_modals() {
        let mut ui = AutomationUiState {
            engine_available: true,
            editor: Some(AutomationJobEditorState::new_create(
                &[],
                &[],
                0,
                &FixedOffsetCalendar::new(0),
            )),
            confirm_delete_job: Some(("aut-1".to_string(), "Job".to_string())),
            toggling_job_id: Some("aut-1".to_string()),
            running_job_id: Some("aut-2".to_string()),
            ..Default::default()
        };

        apply_automation_engine_availability(&mut ui, false);
        assert!(!ui.engine_available);
        assert!(ui.editor.is_none());
        assert!(ui.confirm_delete_job.is_none());
        assert!(ui.toggling_job_id.is_none());
        assert!(ui.running_job_id.is_none());

        apply_automation_engine_availability(&mut ui, true);
        assert!(ui.engine_available);
    }

    #[test]
    fn automation_session_delete_guard_message_lists_blocking_jobs() {
        let msg = automation_session_delete_guard_message(&[
            "Báo cáo sáng".to_string(),
            "  ".to_string(),
            "Tổng kết tuần".to_string(),
        ]);
        assert!(msg.contains("Báo cáo sáng"), "unexpected message: {msg}");
        assert!(msg.contains("Tổng kết tuần"), "unexpected message: {msg}");
        assert!(msg.contains("2"), "unexpected message: {msg}");

        let fallback = automation_session_delete_guard_message(&[]);
        assert!(fallback.contains("lịch tự động"), "{fallback}");
    }

    #[test]
    fn automation_labels_and_card_summaries() {
        let cal = test_calendar();
        let first_ms = local_ms(&cal, 2026, 12, 25, 9, 30);

        assert_eq!(
            automation_run_status_label(AutomationRunStatus::Dispatching),
            "Đang xử lý"
        );
        assert_eq!(
            automation_run_status_label(AutomationRunStatus::Triggered),
            "Đã chạy"
        );
        assert_eq!(
            automation_run_status_label(AutomationRunStatus::Skipped),
            "Đã bỏ qua"
        );
        assert_eq!(
            automation_run_status_label(AutomationRunStatus::Failed),
            "Thất bại"
        );
        assert_eq!(
            automation_trigger_source_label(AutomationTriggerSource::Manual),
            "Thủ công"
        );
        assert_eq!(
            automation_trigger_source_label(AutomationTriggerSource::Schedule),
            "Định kỳ"
        );

        let job = AutomationJob {
            name: "Daily".to_string(),
            enabled: true,
            next_run_at_ms: Some(first_ms),
            action: AutomationAction {
                kind: AutomationActionKind::Workflow,
                template_id: "wft-1".to_string(),
                template_name: "Review".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        let next = automation_next_run_label(&job, &cal);
        assert!(next.contains("25/12"), "unexpected next label: {next}");
        assert_eq!(automation_action_summary(&job), "Workflow: Review");

        let mut disabled = job.clone();
        disabled.enabled = false;
        assert_eq!(
            automation_next_run_label(&disabled, &cal),
            "Đã tắt — lịch tạm dừng."
        );

        // sorted_jobs: enabled first, then name ascending.
        let mut ui = AutomationUiState::default();
        ui.jobs.push(AutomationJob {
            name: "Zulu".to_string(),
            enabled: false,
            ..Default::default()
        });
        ui.jobs.push(AutomationJob {
            name: "Beta".to_string(),
            enabled: true,
            ..Default::default()
        });
        ui.jobs.push(AutomationJob {
            name: "Alpha".to_string(),
            enabled: true,
            ..Default::default()
        });
        let sorted: Vec<&str> = ui.sorted_jobs().iter().map(|j| j.name.as_str()).collect();
        assert_eq!(sorted, vec!["Alpha", "Beta", "Zulu"]);
    }
}
