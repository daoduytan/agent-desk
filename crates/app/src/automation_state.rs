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
    MAX_AUTOMATION_FOLLOW_UP_STEPS, MAX_AUTOMATION_FOLLOW_UP_TEMPLATES,
    MAX_AUTOMATION_INTERVAL_MINUTES, MAX_AUTOMATION_NAME_CHARS, MAX_AUTOMATION_RUN_ATS,
    MAX_AUTOMATION_SKIP_DATES, MAX_AUTOMATION_TIMES_OF_DAY, next_occurrence,
    normalize_automation_action, normalize_automation_schedule, parse_skip_date, parse_time_of_day,
};
use agent_desk_core::models::{AgentType, Project, Session, SessionGroup};
use agent_desk_core::workflow::{WorkflowSessionMode, WorkflowStepKind, WorkflowTemplate};

use crate::workflow_state::{
    WorkflowStepDraft, insert_variable_in_step_list, move_step_in_list,
    remove_step_from_list_with_min, set_step_mode_in_list, set_target_session_in_list,
};

/// Maximum inclusive days allowed in a single skip-date range addition (mirrors `agent-manager`).
pub const MAX_SKIP_DATE_RANGE_DAYS: usize = 90;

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
    SkipDateFrom,
    SkipDateTo,
    Prompt,
    InputTitle,
    InputDescription,
}

/// Pure draft state for creating or editing a scheduled [`AutomationJob`].
///
/// Supports both core fields and all Stage 4D-2 advanced fields (`timesOfDay`,
/// `runAts`, `skipWeekdays`, `skipDates`, `followUpTemplateIds`, `followUpSteps`).
#[derive(Debug, Clone)]
pub struct AutomationJobEditorState {
    pub editing_job_id: Option<String>,
    pub name: String,
    pub enabled: bool,
    pub auto_approve: bool,
    pub title_timestamp: bool,
    pub schedule_kind: AutomationScheduleKind,
    /// Pending `"YYYY-MM-DD HH:MM"` local wall-clock input for `Once` schedules.
    pub once_datetime_input: String,
    /// Committed `"YYYY-MM-DD HH:MM"` timestamps for `Once` schedules (sorted, deduped).
    pub once_run_ats: Vec<String>,
    /// Pending `"HH:MM"` input for `Daily`/`Weekly`/`Monthly` schedules.
    pub time_of_day_input: String,
    /// Committed `"HH:MM"` slots for `Daily`/`Weekly`/`Monthly` schedules (sorted, deduped).
    pub times_of_day: Vec<String>,
    /// Selected weekdays `0=Sun..=6=Sat` for `Weekly` schedules.
    pub weekdays: Vec<u8>,
    /// Comma separated days of month (e.g. `"1, 15"`) for `Monthly` schedules.
    pub days_of_month_input: String,
    /// Whole minutes for `Interval` schedules.
    pub interval_minutes_input: String,
    /// Excluded weekdays `0=Sun..=6=Sat` for `Daily`/`Monthly`/`Interval` schedules.
    pub skip_weekdays: Vec<u8>,
    /// Excluded calendar dates `"YYYY-MM-DD"` (sorted, deduped) for all kinds except `Once`.
    pub skip_dates: Vec<String>,
    /// Pending `"YYYY-MM-DD"` single date or range start input.
    pub skip_date_from_input: String,
    /// Optional `"YYYY-MM-DD"` range end input.
    pub skip_date_to_input: String,
    /// Inline validation error surfaced next to skip-date controls.
    pub skip_date_error: Option<String>,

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
    pub script_id: String,
    pub script_command: String,
    pub script_timeout_secs: Option<u64>,

    // -- Follow-up chain (optional, max 5 templates + 10 custom steps) ----
    pub follow_up_template_ids: Vec<String>,
    /// Snapshot names aligned by index with `follow_up_template_ids` (fallback if deleted).
    pub follow_up_template_names: Vec<String>,
    pub follow_up_steps: Vec<WorkflowStepDraft>,
    pub active_follow_up_step_index: usize,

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

    /// Creates a create-form draft pre-filled from a [`WorkflowTemplate`] shortcut.
    pub fn new_from_template(
        template: &WorkflowTemplate,
        projects: &[Project],
        templates: &[WorkflowTemplate],
        now_ms: i64,
        calendar: &dyn LocalCalendar,
    ) -> Self {
        let mut ed = Self::new_create(projects, templates, now_ms, calendar);
        ed.name = template.name.trim().to_string();
        ed.schedule_kind = AutomationScheduleKind::Daily;
        ed.action_kind = AutomationActionKind::Workflow;
        ed.template_id = template.id.clone();
        ed.template_name = template.name.clone();
        ed.auto_approve = template.auto_approve;

        let default_proj = template.default_project_name.trim().to_lowercase();
        let matched = if default_proj.is_empty() {
            None
        } else {
            projects
                .iter()
                .find(|p| p.name.trim().to_lowercase() == default_proj)
        };
        if let Some(proj) = matched.or_else(|| projects.first()) {
            ed.workspace_path = proj.path.clone();
            ed.project_name = proj.name.clone();
            ed.node_id = proj.node_id.clone();
        }
        ed
    }

    /// Creates an edit-form draft from a persisted [`AutomationJob`], loading
    /// both core and advanced fields directly for editing.
    pub fn from_existing(job: &AutomationJob, calendar: &dyn LocalCalendar) -> Self {
        let mut ed = Self::blank();
        ed.editing_job_id = Some(job.id.clone());
        ed.name = job.name.clone();
        ed.enabled = job.enabled;
        ed.auto_approve = job.auto_approve;
        ed.title_timestamp = job.title_timestamp.unwrap_or(true);
        ed.schedule_kind = job.schedule.kind;
        ed.time_of_day_input.clear();
        ed.once_datetime_input.clear();

        let sc = &job.schedule;
        match sc.kind {
            AutomationScheduleKind::Once => {
                let mut raw_ms: Vec<i64> = if !sc.run_ats_ms.is_empty() {
                    sc.run_ats_ms.clone()
                } else {
                    sc.run_at_ms.into_iter().collect()
                };
                raw_ms.sort_unstable();
                raw_ms.dedup();
                ed.once_run_ats = raw_ms
                    .into_iter()
                    .map(|ms| format_local_naive(ms, calendar))
                    .collect();
            }
            AutomationScheduleKind::Daily
            | AutomationScheduleKind::Weekly
            | AutomationScheduleKind::Monthly => {
                let mut times = effective_times_of_day(sc);
                times.sort();
                times.dedup();
                ed.times_of_day = times;
                if sc.kind == AutomationScheduleKind::Weekly {
                    ed.weekdays = sc.weekdays.clone();
                    ed.weekdays.sort_unstable();
                    ed.weekdays.dedup();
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
        if matches!(
            sc.kind,
            AutomationScheduleKind::Daily
                | AutomationScheduleKind::Monthly
                | AutomationScheduleKind::Interval
        ) {
            ed.skip_weekdays = sc.skip_weekdays.clone();
            ed.skip_weekdays.sort_unstable();
            ed.skip_weekdays.dedup();
        }
        if sc.kind != AutomationScheduleKind::Once {
            ed.skip_dates = sc.skip_dates.clone();
            ed.skip_dates.sort();
            ed.skip_dates.dedup();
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
        ed.script_id = act.script_id.clone();
        ed.script_command = act.script_command.clone();
        ed.script_timeout_secs = act.script_timeout_secs;
        ed.template_name = act.template_name.clone();
        ed.input_title = act.input_title.clone();
        ed.input_description = act.input_description.clone();
        ed.follow_up_template_ids = act.follow_up_template_ids.clone();
        ed.follow_up_template_names = (0..act.follow_up_template_ids.len())
            .map(|i| {
                act.follow_up_template_names
                    .get(i)
                    .cloned()
                    .unwrap_or_default()
            })
            .collect();
        ed.follow_up_steps = act
            .follow_up_steps
            .iter()
            .filter(|step| {
                matches!(
                    step.kind,
                    WorkflowStepKind::AgentPrompt | WorkflowStepKind::Checkpoint
                )
            })
            .map(WorkflowStepDraft::from_spec)
            .collect();
        ed.active_follow_up_step_index = 0;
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

    /// Toggles excluded weekday `day` (`0=Sun..=6=Sat`) for Daily/Monthly/Interval schedules.
    pub fn toggle_skip_weekday(&mut self, day: u8) {
        if day > 6 {
            return;
        }
        if let Some(pos) = self.skip_weekdays.iter().position(|d| *d == day) {
            self.skip_weekdays.remove(pos);
        } else {
            self.skip_weekdays.push(day);
            self.skip_weekdays.sort_unstable();
        }
    }

    /// Parses and adds `time_of_day_input` (`HH:MM`) to `times_of_day` (sorted, deduped, max 24).
    pub fn add_time_of_day(&mut self) -> Result<(), String> {
        let raw = self.time_of_day_input.trim();
        let (hour, minute) =
            parse_time_of_day(raw).map_err(|_| ERR_TIME_OF_DAY_FORMAT.to_string())?;
        let formatted = format!("{hour:02}:{minute:02}");
        if self.times_of_day.contains(&formatted) {
            self.time_of_day_input.clear();
            self.error = None;
            return Ok(());
        }
        if self.times_of_day.len() >= MAX_AUTOMATION_TIMES_OF_DAY {
            return Err(format!(
                "Tối đa {MAX_AUTOMATION_TIMES_OF_DAY} khung giờ trong ngày."
            ));
        }
        self.times_of_day.push(formatted);
        self.times_of_day.sort();
        self.time_of_day_input.clear();
        self.error = None;
        Ok(())
    }

    /// Removes the committed time slot at `index`.
    pub fn remove_time_of_day(&mut self, index: usize) -> bool {
        if index >= self.times_of_day.len() {
            return false;
        }
        self.times_of_day.remove(index);
        self.error = None;
        true
    }

    /// Parses and adds `once_datetime_input` (`YYYY-MM-DD HH:MM`) to `once_run_ats` (max 20).
    pub fn add_once_run_at(&mut self, calendar: &dyn LocalCalendar) -> Result<(), String> {
        let (year, month, day, hour, minute) =
            parse_once_datetime_input(&self.once_datetime_input)?;
        let new_ms = calendar
            .local_to_utc_ms(year, month, day, hour, minute, 0)
            .ok_or_else(|| ERR_ONCE_TO_UTC.to_string())?;
        let mut entries: Vec<(i64, String)> = Vec::with_capacity(self.once_run_ats.len() + 1);
        for existing in &self.once_run_ats {
            if let Ok((ey, em, ed, eh, emin)) = parse_once_datetime_input(existing)
                && let Some(ems) = calendar.local_to_utc_ms(ey, em, ed, eh, emin, 0)
            {
                if ems == new_ms {
                    self.once_datetime_input.clear();
                    self.error = None;
                    return Ok(());
                }
                entries.push((ems, format_local_naive(ems, calendar)));
            }
        }
        if entries.len() >= MAX_AUTOMATION_RUN_ATS {
            return Err(format!(
                "Tối đa {MAX_AUTOMATION_RUN_ATS} mốc thời gian cho lịch một lần."
            ));
        }
        entries.push((new_ms, format_local_naive(new_ms, calendar)));
        entries.sort_by_key(|(ms, _)| *ms);
        entries.dedup_by_key(|(ms, _)| *ms);
        self.once_run_ats = entries.into_iter().map(|(_, label)| label).collect();
        self.once_datetime_input.clear();
        self.error = None;
        Ok(())
    }

    /// Removes the committed one-shot timestamp at `index`.
    pub fn remove_once_run_at(&mut self, index: usize) -> bool {
        if index >= self.once_run_ats.len() {
            return false;
        }
        self.once_run_ats.remove(index);
        self.error = None;
        true
    }

    /// Expands `skip_date_from_input` (and optional `skip_date_to_input`) and merges into `skip_dates`.
    pub fn add_skip_dates_from_inputs(&mut self) -> Result<usize, String> {
        let expanded =
            match expand_skip_date_range(&self.skip_date_from_input, &self.skip_date_to_input) {
                Ok(dates) => dates,
                Err(err) => {
                    self.skip_date_error = Some(err.clone());
                    return Err(err);
                }
            };
        let mut merged = self.skip_dates.clone();
        let before = merged.len();
        for d in expanded {
            if !merged.contains(&d) {
                merged.push(d);
            }
        }
        if merged.len() > MAX_AUTOMATION_SKIP_DATES {
            let err = format!("Tổng số ngày loại trừ tối đa {MAX_AUTOMATION_SKIP_DATES} ngày.");
            self.skip_date_error = Some(err.clone());
            return Err(err);
        }
        merged.sort();
        let added = merged.len().saturating_sub(before);
        self.skip_dates = merged;
        self.skip_date_from_input.clear();
        self.skip_date_to_input.clear();
        self.skip_date_error = None;
        self.error = None;
        Ok(added)
    }

    /// Removes `date` (`YYYY-MM-DD`) from `skip_dates`.
    pub fn remove_skip_date(&mut self, date: &str) -> bool {
        let before = self.skip_dates.len();
        self.skip_dates.retain(|d| d != date);
        let removed = self.skip_dates.len() != before;
        if removed {
            self.skip_date_error = None;
        }
        removed
    }

    /// Clears all excluded calendar dates.
    pub fn clear_skip_dates(&mut self) {
        self.skip_dates.clear();
        self.skip_date_error = None;
    }

    /// Appends a follow-up workflow template (deduped, max 5).
    pub fn add_follow_up_template(
        &mut self,
        template_id: &str,
        template_name: &str,
    ) -> Result<(), String> {
        let id = template_id.trim();
        if id.is_empty() {
            return Err("Template không hợp lệ.".to_string());
        }
        if self
            .follow_up_template_ids
            .iter()
            .any(|existing| existing == id)
        {
            return Ok(());
        }
        if self.follow_up_template_ids.len() >= MAX_AUTOMATION_FOLLOW_UP_TEMPLATES {
            return Err(format!(
                "Tối đa {MAX_AUTOMATION_FOLLOW_UP_TEMPLATES} workflow template tiếp nối."
            ));
        }
        self.follow_up_template_ids.push(id.to_string());
        self.follow_up_template_names.resize(
            self.follow_up_template_ids.len().saturating_sub(1),
            String::new(),
        );
        self.follow_up_template_names
            .push(template_name.trim().to_string());
        self.error = None;
        Ok(())
    }

    /// Removes the follow-up workflow template at `index`.
    pub fn remove_follow_up_template(&mut self, index: usize) -> bool {
        if index >= self.follow_up_template_ids.len() {
            return false;
        }
        self.follow_up_template_ids.remove(index);
        if index < self.follow_up_template_names.len() {
            self.follow_up_template_names.remove(index);
        }
        true
    }

    /// Moves the follow-up workflow template at `index` up or down by one slot.
    pub fn move_follow_up_template(&mut self, index: usize, up: bool) -> bool {
        let len = self.follow_up_template_ids.len();
        if index >= len {
            return false;
        }
        let target = if up {
            if index == 0 {
                return false;
            }
            index - 1
        } else {
            if index + 1 >= len {
                return false;
            }
            index + 1
        };
        self.follow_up_template_names.resize(len, String::new());
        self.follow_up_template_ids.swap(index, target);
        self.follow_up_template_names.swap(index, target);
        true
    }

    /// Resolves display label for follow-up template at `index` (live template -> snapshot -> ID).
    pub fn follow_up_template_label(&self, index: usize) -> String {
        let Some(id) = self.follow_up_template_ids.get(index) else {
            return String::new();
        };
        if let Some(tpl) = self.templates.iter().find(|t| t.id == *id)
            && !tpl.name.trim().is_empty()
        {
            return tpl.name.trim().to_string();
        }
        if let Some(saved) = self.follow_up_template_names.get(index)
            && !saved.trim().is_empty()
        {
            return saved.trim().to_string();
        }
        id.clone()
    }

    /// Appends a custom follow-up step (`AgentPrompt` or `Checkpoint`), max 10.
    #[cfg(test)]
    pub fn add_follow_up_step(&mut self, kind: WorkflowStepKind) -> bool {
        self.add_follow_up_step_with_mode(kind, WorkflowSessionMode::Continue)
    }

    /// Appends a custom follow-up step with a specific `WorkflowSessionMode`, max 10.
    pub fn add_follow_up_step_with_mode(
        &mut self,
        kind: WorkflowStepKind,
        session_mode: WorkflowSessionMode,
    ) -> bool {
        if self.follow_up_steps.len() >= MAX_AUTOMATION_FOLLOW_UP_STEPS {
            return false;
        }
        let step = match kind {
            WorkflowStepKind::Checkpoint => WorkflowStepDraft::checkpoint(),
            _ => WorkflowStepDraft::agent_prompt(session_mode),
        };
        self.follow_up_steps.push(step);
        self.active_follow_up_step_index = self.follow_up_steps.len().saturating_sub(1);
        self.error = None;
        true
    }

    /// Removes a custom follow-up step (allowing the list to become empty).
    pub fn remove_follow_up_step(&mut self, index: usize) -> bool {
        remove_step_from_list_with_min(
            &mut self.follow_up_steps,
            &mut self.active_follow_up_step_index,
            index,
            0,
        )
    }

    /// Moves a custom follow-up step up or down by one slot.
    pub fn move_follow_up_step(&mut self, index: usize, up: bool) -> bool {
        let to = if up {
            match index.checked_sub(1) {
                Some(prev) => prev,
                None => return false,
            }
        } else {
            index.saturating_add(1)
        };
        move_step_in_list(
            &mut self.follow_up_steps,
            &mut self.active_follow_up_step_index,
            index,
            to,
        )
    }

    /// Selects the active custom follow-up step for editing.
    pub fn select_follow_up_step(&mut self, index: usize) -> bool {
        if index >= self.follow_up_steps.len() {
            return false;
        }
        self.active_follow_up_step_index = index;
        true
    }

    /// Updates session mode on a custom follow-up `AgentPrompt` step.
    pub fn set_follow_up_step_mode(&mut self, index: usize, mode: WorkflowSessionMode) -> bool {
        set_step_mode_in_list(&mut self.follow_up_steps, index, mode)
    }

    /// Updates target session on a custom follow-up `AgentPrompt` step.
    pub fn set_follow_up_step_target_session(&mut self, index: usize, session_id: &str) -> bool {
        set_target_session_in_list(&mut self.follow_up_steps, index, session_id)
    }

    /// Inserts a template variable token into a custom follow-up `AgentPrompt` step.
    pub fn insert_follow_up_step_variable(&mut self, index: usize, token: &str) -> bool {
        insert_variable_in_step_list(&mut self.follow_up_steps, index, token)
    }

    /// Returns a concise Vietnamese preview of the execution chain when follow-ups exist.
    pub fn follow_up_chain_preview(&self) -> Option<String> {
        if self.follow_up_template_ids.is_empty() && self.follow_up_steps.is_empty() {
            return None;
        }
        let primary = match self.action_kind {
            AutomationActionKind::Workflow => {
                let saved = self.template_name.trim();
                if !saved.is_empty() {
                    saved.to_string()
                } else {
                    self.templates
                        .iter()
                        .find(|t| t.id == self.template_id)
                        .map(|t| t.name.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "Workflow".to_string())
                }
            }
            AutomationActionKind::Session => match self.session_mode {
                AutomationSessionMode::Existing => "Phiên có sẵn".to_string(),
                AutomationSessionMode::New => "Phiên mới".to_string(),
            },
            AutomationActionKind::Script => "Script".to_string(),
        };
        let mut parts = vec![primary];
        for i in 0..self.follow_up_template_ids.len() {
            let label = self.follow_up_template_label(i);
            if !label.is_empty() {
                parts.push(label);
            }
        }
        if !self.follow_up_steps.is_empty() {
            parts.push(format!("+{} bước tùy chỉnh", self.follow_up_steps.len()));
        }
        Some(format!("Chuỗi chạy: {}", parts.join(" → ")))
    }

    /// Builds a normalized [`AutomationSchedule`] from the draft, merging any
    /// non-empty pending slot input so un-clicked values are never silently lost.
    pub fn build_schedule(
        &self,
        calendar: &dyn LocalCalendar,
    ) -> Result<AutomationSchedule, String> {
        let mut sc = AutomationSchedule {
            kind: self.schedule_kind,
            ..Default::default()
        };
        match self.schedule_kind {
            AutomationScheduleKind::Once => {
                let mut run_ats: Vec<i64> = Vec::with_capacity(self.once_run_ats.len() + 1);
                for raw in &self.once_run_ats {
                    let (y, m, d, h, min) = parse_once_datetime_input(raw)?;
                    let ms = calendar
                        .local_to_utc_ms(y, m, d, h, min, 0)
                        .ok_or_else(|| ERR_ONCE_TO_UTC.to_string())?;
                    run_ats.push(ms);
                }
                let pending = self.once_datetime_input.trim();
                if !pending.is_empty() {
                    let (y, m, d, h, min) = parse_once_datetime_input(pending)?;
                    let ms = calendar
                        .local_to_utc_ms(y, m, d, h, min, 0)
                        .ok_or_else(|| ERR_ONCE_TO_UTC.to_string())?;
                    run_ats.push(ms);
                }
                if run_ats.is_empty() {
                    return Err(ERR_ONCE_DATETIME_FORMAT.to_string());
                }
                sc.run_ats_ms = run_ats;
            }
            AutomationScheduleKind::Daily
            | AutomationScheduleKind::Weekly
            | AutomationScheduleKind::Monthly => {
                let mut times = self.times_of_day.clone();
                let pending = self.time_of_day_input.trim();
                if !pending.is_empty() {
                    let (h, min) = parse_time_of_day(pending)
                        .map_err(|_| ERR_TIME_OF_DAY_FORMAT.to_string())?;
                    times.push(format!("{h:02}:{min:02}"));
                }
                if times.is_empty() {
                    return Err(ERR_TIME_OF_DAY_FORMAT.to_string());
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
        if matches!(
            self.schedule_kind,
            AutomationScheduleKind::Daily
                | AutomationScheduleKind::Monthly
                | AutomationScheduleKind::Interval
        ) {
            sc.skip_weekdays = self.skip_weekdays.clone();
        }
        if self.schedule_kind != AutomationScheduleKind::Once {
            sc.skip_dates = self.skip_dates.clone();
        }
        normalize_automation_schedule(sc).map_err(|err| err.to_string())
    }

    /// Builds a normalized [`AutomationAction`] from the draft (including edited follow-ups).
    pub fn build_action(&self) -> Result<AutomationAction, String> {
        let follow_up_template_names: Vec<String> = (0..self.follow_up_template_ids.len())
            .map(|i| self.follow_up_template_label(i))
            .collect();
        let follow_up_steps = self
            .follow_up_steps
            .iter()
            .map(WorkflowStepDraft::to_spec)
            .collect();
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
            follow_up_template_ids: self.follow_up_template_ids.clone(),
            follow_up_template_names,
            script_id: self.script_id.trim().to_string(),
            script_command: self.script_command.trim().to_string(),
            script_timeout_secs: self.script_timeout_secs,
            follow_up_steps,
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
            once_run_ats: Vec::new(),
            time_of_day_input: "09:00".to_string(),
            times_of_day: Vec::new(),
            weekdays: Vec::new(),
            days_of_month_input: "1".to_string(),
            interval_minutes_input: "60".to_string(),
            skip_weekdays: Vec::new(),
            skip_dates: Vec::new(),
            skip_date_from_input: String::new(),
            skip_date_to_input: String::new(),
            skip_date_error: None,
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
            script_id: String::new(),
            script_command: String::new(),
            script_timeout_secs: None,
            follow_up_template_ids: Vec::new(),
            follow_up_template_names: Vec::new(),
            follow_up_steps: Vec::new(),
            active_follow_up_step_index: 0,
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
    /// Job card highlighted after jumping from Spotlight (`Cmd+K`).
    pub focused_job_id: Option<String>,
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
        AutomationActionKind::Script => {
            let cmd = act.script_command.trim();
            let id = act.script_id.trim();
            if !cmd.is_empty() {
                format!("Script: {cmd}")
            } else if !id.is_empty() {
                format!("Script: {id}")
            } else {
                "Script".to_string()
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

/// Expands a single `"YYYY-MM-DD"` date (when `to_raw` is empty) or an inclusive
/// date range `from_raw..=to_raw` into sorted normalized strings (max 90 days).
pub fn expand_skip_date_range(from_raw: &str, to_raw: &str) -> Result<Vec<String>, String> {
    let from_trim = from_raw.trim();
    if from_trim.is_empty() {
        return Err("Vui lòng nhập ngày bắt đầu (YYYY-MM-DD).".to_string());
    }
    let from_norm = parse_skip_date(from_trim)
        .map_err(|_| "Ngày bắt đầu không hợp lệ (YYYY-MM-DD).".to_string())?;
    let to_trim = to_raw.trim();
    if to_trim.is_empty() {
        return Ok(vec![from_norm]);
    }
    let to_norm = parse_skip_date(to_trim)
        .map_err(|_| "Ngày kết thúc không hợp lệ (YYYY-MM-DD).".to_string())?;
    if from_norm > to_norm {
        return Err("Ngày kết thúc phải lớn hơn hoặc bằng ngày bắt đầu.".to_string());
    }
    let (mut y, mut m, mut d) = split_iso_date(&from_norm);
    let mut out = Vec::new();
    loop {
        if out.len() >= MAX_SKIP_DATE_RANGE_DAYS {
            return Err(format!(
                "Mỗi lần thêm khoảng ngày tối đa {MAX_SKIP_DATE_RANGE_DAYS} ngày."
            ));
        }
        let current = format!("{y:04}-{m:02}-{d:02}");
        let done = current == to_norm;
        out.push(current);
        if done {
            break;
        }
        (y, m, d) = next_civil_day(y, m, d);
    }
    Ok(out)
}

fn split_iso_date(iso: &str) -> (i32, u8, u8) {
    let mut parts = iso.split('-');
    let y = parts
        .next()
        .and_then(|p| p.parse::<i32>().ok())
        .unwrap_or(1970);
    let m = parts.next().and_then(|p| p.parse::<u8>().ok()).unwrap_or(1);
    let d = parts.next().and_then(|p| p.parse::<u8>().ok()).unwrap_or(1);
    (y, m, d)
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn next_civil_day(year: i32, month: u8, day: u8) -> (i32, u8, u8) {
    if day < days_in_month(year, month) {
        (year, month, day + 1)
    } else if month < 12 {
        (year, month + 1, 1)
    } else {
        (year + 1, 1, 1)
    }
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
    let time_text = if times.len() <= 4 {
        times.join(", ")
    } else {
        format!(
            "{} +{}",
            times[..3].join(", "),
            times.len().saturating_sub(3)
        )
    };
    let mut suffix = String::new();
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
    fn editor_loads_edits_and_clears_advanced_fields_on_existing_job() {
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
        assert_eq!(
            ed.times_of_day,
            vec!["09:00".to_string(), "18:00".to_string()]
        );
        assert_eq!(ed.time_of_day_input, "");
        assert_eq!(ed.skip_weekdays, vec![0, 6]);
        assert_eq!(ed.skip_dates, vec!["2026-12-25".to_string()]);
        assert_eq!(ed.follow_up_template_ids, vec!["wft-1".to_string()]);
        assert_eq!(ed.follow_up_steps.len(), 1);
        assert!(
            ed.follow_up_chain_preview()
                .as_deref()
                .unwrap_or("")
                .contains("Follow-up")
        );

        // Replace 09:00 with 10:00 via remove + pending input merge, keep 18:00.
        assert!(ed.remove_time_of_day(0));
        ed.name = "Renamed daily".to_string();
        ed.time_of_day_input = "10:00".to_string();

        let patch = ed.build_update_patch(&cal).expect("update patch");
        assert_eq!(patch.name.as_deref(), Some("Renamed daily"));

        let sc = patch.schedule.expect("schedule patch");
        assert_eq!(
            sc.times_of_day,
            vec!["10:00".to_string(), "18:00".to_string()],
        );
        assert_eq!(sc.skip_weekdays, vec![0, 6]);
        assert_eq!(sc.skip_dates, vec!["2026-12-25".to_string()]);

        // Clearing advanced fields genuinely clears them in the patch (no silent re-injection).
        ed.toggle_skip_weekday(0);
        ed.toggle_skip_weekday(6);
        ed.clear_skip_dates();
        assert!(ed.remove_follow_up_template(0));
        assert!(ed.remove_follow_up_step(0));
        assert!(ed.follow_up_chain_preview().is_none());

        let cleared = ed.build_update_patch(&cal).expect("cleared patch");
        let cleared_sc = cleared.schedule.expect("schedule");
        assert!(cleared_sc.skip_weekdays.is_empty());
        assert!(cleared_sc.skip_dates.is_empty());
        let cleared_act = cleared.action.expect("action");
        assert!(cleared_act.follow_up_template_ids.is_empty());
        assert!(cleared_act.follow_up_steps.is_empty());
    }

    #[test]
    fn editor_multi_times_once_and_skip_date_range_helpers() {
        let cal = test_calendar();
        let now = local_ms(&cal, 2026, 12, 17, 8, 0);
        let mut ed = AutomationJobEditorState::new_create(&[], &[], now, &cal);
        ed.schedule_kind = AutomationScheduleKind::Daily;

        // Add default 09:00, then 07:30 (sorted), duplicate ignored.
        assert!(ed.add_time_of_day().is_ok());
        assert_eq!(ed.time_of_day_input, "");
        ed.time_of_day_input = "07:30".to_string();
        assert!(ed.add_time_of_day().is_ok());
        ed.time_of_day_input = "09:00".to_string();
        assert!(ed.add_time_of_day().is_ok());
        assert_eq!(
            ed.times_of_day,
            vec!["07:30".to_string(), "09:00".to_string()]
        );

        // Invalid time rejected.
        ed.time_of_day_input = "25:00".to_string();
        assert!(ed.add_time_of_day().is_err());

        // Multi-once sorted & deduped.
        ed.schedule_kind = AutomationScheduleKind::Once;
        ed.once_datetime_input = "2026-12-30 14:00".to_string();
        assert!(ed.add_once_run_at(&cal).is_ok());
        ed.once_datetime_input = "2026-12-20 09:00".to_string();
        assert!(ed.add_once_run_at(&cal).is_ok());
        ed.once_datetime_input = "2026-12-20 09:00".to_string();
        assert!(ed.add_once_run_at(&cal).is_ok());
        assert_eq!(
            ed.once_run_ats,
            vec![
                "2026-12-20 09:00".to_string(),
                "2026-12-30 14:00".to_string()
            ]
        );
        assert!(ed.remove_once_run_at(0));
        assert_eq!(ed.once_run_ats, vec!["2026-12-30 14:00".to_string()]);

        // Skip-date range across year boundary and leap year.
        let across_year = expand_skip_date_range("2026-12-30", "2027-01-02").expect("range");
        assert_eq!(
            across_year,
            vec!["2026-12-30", "2026-12-31", "2027-01-01", "2027-01-02"]
        );
        let leap = expand_skip_date_range("2028-02-28", "2028-03-01").expect("leap");
        assert_eq!(leap, vec!["2028-02-28", "2028-02-29", "2028-03-01"]);

        // Reversed and >90-day ranges rejected.
        assert!(expand_skip_date_range("2026-12-10", "2026-12-05").is_err());
        assert_eq!(
            expand_skip_date_range("2026-01-01", "2026-03-31")
                .expect("90 days")
                .len(),
            90
        );
        assert!(expand_skip_date_range("2026-01-01", "2026-04-01").is_err());

        // Editor skip_dates add/remove.
        ed.skip_date_from_input = "2026-12-24".to_string();
        ed.skip_date_to_input = "2026-12-26".to_string();
        assert_eq!(ed.add_skip_dates_from_inputs().expect("add range"), 3);
        assert_eq!(
            ed.skip_dates,
            vec!["2026-12-24", "2026-12-25", "2026-12-26"]
        );
        assert!(ed.remove_skip_date("2026-12-25"));
        assert_eq!(ed.skip_dates, vec!["2026-12-24", "2026-12-26"]);

        // Schedule summary does not duplicate (+N khung giờ) when slots are shown.
        let two_times = AutomationSchedule {
            kind: AutomationScheduleKind::Daily,
            time_of_day: "08:00".to_string(),
            times_of_day: vec!["08:00".to_string(), "18:00".to_string()],
            ..Default::default()
        };
        assert_eq!(
            format_automation_schedule_summary(&two_times, &cal),
            "Hàng ngày · 08:00, 18:00"
        );
        let five_times = AutomationSchedule {
            kind: AutomationScheduleKind::Daily,
            time_of_day: "08:00".to_string(),
            times_of_day: vec![
                "08:00".into(),
                "09:00".into(),
                "10:00".into(),
                "11:00".into(),
                "12:00".into(),
            ],
            ..Default::default()
        };
        assert_eq!(
            format_automation_schedule_summary(&five_times, &cal),
            "Hàng ngày · 08:00, 09:00, 10:00 +2"
        );
    }

    #[test]
    fn editor_new_from_template_and_follow_up_chain_helpers() {
        let cal = test_calendar();
        let now = local_ms(&cal, 2026, 12, 17, 8, 0);
        let projects = vec![
            Project {
                id: "p1".into(),
                name: "alpha".into(),
                path: "/tmp/alpha".into(),
                node_id: "node-1".into(),
                ..Default::default()
            },
            Project {
                id: "p2".into(),
                name: "Beta".into(),
                path: "/tmp/beta".into(),
                node_id: "node-2".into(),
                ..Default::default()
            },
        ];
        let tpl = WorkflowTemplate {
            id: "wft-rev".into(),
            name: "Daily Review".into(),
            default_project_name: "beta".into(),
            auto_approve: true,
            ..Default::default()
        };
        let mut ed = AutomationJobEditorState::new_from_template(
            &tpl,
            &projects,
            std::slice::from_ref(&tpl),
            now,
            &cal,
        );
        assert_eq!(ed.name, "Daily Review");
        assert_eq!(ed.schedule_kind, AutomationScheduleKind::Daily);
        assert_eq!(ed.action_kind, AutomationActionKind::Workflow);
        assert_eq!(ed.template_id, "wft-rev");
        assert_eq!(ed.workspace_path, "/tmp/beta");
        assert_eq!(ed.project_name, "Beta");
        assert!(ed.auto_approve);

        // Follow-up templates reorder & fallback label for deleted template.
        assert!(ed.add_follow_up_template("wft-a", "Step A").is_ok());
        assert!(ed.add_follow_up_template("wft-rev", "Old Name").is_ok());
        assert_eq!(ed.follow_up_template_label(0), "Step A");
        assert_eq!(ed.follow_up_template_label(1), "Daily Review");
        assert!(ed.move_follow_up_template(1, true));
        assert_eq!(ed.follow_up_template_ids, vec!["wft-rev", "wft-a"]);

        // Follow-up custom steps up to max 10.
        for _ in 0..MAX_AUTOMATION_FOLLOW_UP_STEPS {
            assert!(ed.add_follow_up_step(WorkflowStepKind::Checkpoint));
        }
        assert!(!ed.add_follow_up_step(WorkflowStepKind::AgentPrompt));
        assert!(ed.remove_follow_up_step(0));
        assert_eq!(ed.follow_up_steps.len(), MAX_AUTOMATION_FOLLOW_UP_STEPS - 1);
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
