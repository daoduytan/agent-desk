use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::de::{Deserializer, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

use crate::models::{
    AgentType, deserialize_null_default, deserialize_opt_agent_type, deserialize_opt_timestamp_ms,
    deserialize_timestamp_ms,
};
use crate::time_parse::add_civil_days;
use crate::workflow::{WorkflowSessionMode, WorkflowStepKind, WorkflowStepSpec, truncate_chars};

use super::AutomationError;

pub const MAX_AUTOMATION_INTERVAL_MINUTES: u32 = 43_200;
pub const MAX_AUTOMATION_TIMES_OF_DAY: usize = 24;
pub const MAX_AUTOMATION_RUN_ATS: usize = 20;
pub const MAX_AUTOMATION_SKIP_DATES: usize = 365;
pub const MAX_AUTOMATION_FOLLOW_UP_TEMPLATES: usize = 5;
pub const MAX_AUTOMATION_FOLLOW_UP_STEPS: usize = 10;
pub const MAX_STORED_AUTOMATION_RUNS: usize = 200;
pub const MAX_AUTOMATION_RUNS_IN_STATE: usize = 40;
pub const MAX_AUTOMATION_NAME_CHARS: usize = 120;
pub const MAX_AUTOMATION_RUN_MESSAGE_CHARS: usize = 500;
pub const MAX_SCHEDULE_SEARCH_DAYS: usize = 731;

static AUTOMATION_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Discriminator describing what caused an automation job to trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationTriggerKind {
    #[default]
    Schedule,
}

impl AutomationTriggerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
        }
    }
}

/// Cadence kind of an [`AutomationSchedule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationScheduleKind {
    #[default]
    Once,
    Daily,
    Weekly,
    Monthly,
    Interval,
}

impl AutomationScheduleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
            Self::Interval => "interval",
        }
    }
}

/// What an automation job runs when it is triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationActionKind {
    #[default]
    Session,
    Workflow,
    Script,
}

impl AutomationActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Workflow => "workflow",
            Self::Script => "script",
        }
    }
}

/// How a `session` automation action targets its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationSessionMode {
    #[default]
    New,
    Existing,
}

impl AutomationSessionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Existing => "existing",
        }
    }
}

/// Lifecycle status of an [`AutomationRun`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationRunStatus {
    #[default]
    Dispatching,
    Triggered,
    Skipped,
    Failed,
}

impl AutomationRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dispatching => "dispatching",
            Self::Triggered => "triggered",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }
}

/// Whether an [`AutomationRun`] was started by the scheduler or manually via Run Now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationTriggerSource {
    #[default]
    Schedule,
    Manual,
}

impl AutomationTriggerSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
            Self::Manual => "manual",
        }
    }
}

/// Scheduling configuration for an automation job.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutomationSchedule {
    pub kind: AutomationScheduleKind,
    #[serde(
        rename = "runAt",
        alias = "runAtMs",
        alias = "run_at_ms",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub run_at_ms: Option<i64>,
    #[serde(
        rename = "runAts",
        alias = "runAtsMs",
        alias = "run_ats_ms",
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_vec_timestamp_ms"
    )]
    pub run_ats_ms: Vec<i64>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub time_of_day: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub times_of_day: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub weekdays: Vec<u8>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub days_of_month: Vec<u8>,
    #[serde(
        default,
        skip_serializing_if = "is_zero_u32",
        deserialize_with = "deserialize_null_default"
    )]
    pub interval_minutes: u32,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub skip_weekdays: Vec<u8>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub skip_dates: Vec<String>,
}

/// Target action executed by an automation job.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutomationAction {
    pub kind: AutomationActionKind,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub workspace_path: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub project_name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub node_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_agent_type"
    )]
    pub agent_type: Option<AgentType>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_automation_session_mode"
    )]
    pub session_mode: Option<AutomationSessionMode>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub session_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub prompt: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub template_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub template_name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub input_title: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub input_description: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub group_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub group_name: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub follow_up_template_ids: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub follow_up_template_names: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub follow_up_steps: Vec<WorkflowStepSpec>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub script_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub script_command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_timeout_secs: Option<u64>,
}

/// Persisted scheduled automation job and its latest run status.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutomationJob {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub enabled: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub auto_approve: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_timestamp: Option<bool>,
    pub trigger_kind: AutomationTriggerKind,
    pub schedule: AutomationSchedule,
    pub action: AutomationAction,
    #[serde(
        rename = "nextRunAt",
        alias = "nextRunAtMs",
        alias = "next_run_at_ms",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub next_run_at_ms: Option<i64>,
    #[serde(
        rename = "lastRunAt",
        alias = "lastRunAtMs",
        alias = "last_run_at_ms",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub last_run_at_ms: Option<i64>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub last_run_id: String,
    #[serde(
        rename = "lastRunStatus",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_run_status"
    )]
    pub last_run_status: Option<AutomationRunStatus>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub last_run_message: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub last_session_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub last_workflow_run_id: String,
    #[serde(
        rename = "createdAt",
        alias = "createdAtMs",
        alias = "created_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub created_at_ms: i64,
    #[serde(
        rename = "updatedAt",
        alias = "updatedAtMs",
        alias = "updated_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub updated_at_ms: i64,
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "deserialize_null_default"
    )]
    pub imported_from_hub: bool,
}

impl AutomationJob {
    /// Reports whether new sessions/runs created by this job should have a local
    /// run timestamp appended to their title (defaults to `true` when unset).
    pub fn should_append_title_timestamp(&self) -> bool {
        self.title_timestamp.unwrap_or(true)
    }
}

/// Record of a single scheduled or manual automation dispatch attempt.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutomationRun {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub job_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub job_name: String,
    pub trigger_source: AutomationTriggerSource,
    #[serde(
        rename = "scheduledFor",
        alias = "scheduledForMs",
        alias = "scheduled_for_ms",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub scheduled_for_ms: Option<i64>,
    pub status: AutomationRunStatus,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub skip_reason: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub message: String,
    pub action_kind: AutomationActionKind,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub project_name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub session_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub workflow_run_id: String,
    #[serde(
        rename = "startedAt",
        alias = "startedAtMs",
        alias = "started_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub started_at_ms: i64,
    #[serde(
        rename = "finishedAt",
        alias = "finishedAtMs",
        alias = "finished_at_ms",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub finished_at_ms: Option<i64>,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

struct OptTimestampProxy(Option<i64>);

impl<'de> Deserialize<'de> for OptTimestampProxy {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self(deserialize_opt_timestamp_ms(deserializer)?))
    }
}

struct TimestampListVisitor;

impl<'de> Visitor<'de> for TimestampListVisitor {
    type Value = Vec<i64>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("null or an array of timestamps")
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Vec::new())
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Vec::new())
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut out = Vec::new();
        while let Some(OptTimestampProxy(ts)) = seq.next_element::<OptTimestampProxy>()? {
            if let Some(ms) = ts {
                out.push(ms);
            }
        }
        Ok(out)
    }
}

pub(crate) fn deserialize_vec_timestamp_ms<'de, D>(deserializer: D) -> Result<Vec<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    deserializer.deserialize_any(TimestampListVisitor)
}

fn deserialize_opt_automation_session_mode<'de, D>(
    deserializer: D,
) -> Result<Option<AutomationSessionMode>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(raw) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "new" => Ok(Some(AutomationSessionMode::New)),
        "existing" => Ok(Some(AutomationSessionMode::Existing)),
        other => Err(serde::de::Error::unknown_variant(
            other,
            &["new", "existing"],
        )),
    }
}

fn deserialize_opt_run_status<'de, D>(
    deserializer: D,
) -> Result<Option<AutomationRunStatus>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(raw) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "dispatching" => Ok(Some(AutomationRunStatus::Dispatching)),
        "triggered" => Ok(Some(AutomationRunStatus::Triggered)),
        "skipped" => Ok(Some(AutomationRunStatus::Skipped)),
        "failed" => Ok(Some(AutomationRunStatus::Failed)),
        other => Err(serde::de::Error::unknown_variant(
            other,
            &["dispatching", "triggered", "skipped", "failed"],
        )),
    }
}

fn invalid_input(code: &'static str, message: impl Into<String>) -> AutomationError {
    AutomationError::InvalidInput {
        code,
        message: message.into(),
    }
}

fn unsupported_agent_error(context: &str, agent: &AgentType) -> AutomationError {
    invalid_input(
        "unsupported_agent",
        format!(
            "Stage 4D-1 currently only supports Antigravity agents ({context} selected {})",
            agent.display_name()
        ),
    )
}

/// Parses a strict 24-hour `"HH:MM"` time string after trimming surrounding whitespace.
pub fn parse_time_of_day(raw: &str) -> Result<(u8, u8), AutomationError> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 5
        || bytes[2] != b':'
        || !bytes[0].is_ascii_digit()
        || !bytes[1].is_ascii_digit()
        || !bytes[3].is_ascii_digit()
        || !bytes[4].is_ascii_digit()
    {
        return Err(invalid_input(
            "invalid_time_of_day",
            "timeOfDay must be in HH:MM format",
        ));
    }
    let hour = (bytes[0] - b'0') * 10 + (bytes[1] - b'0');
    let minute = (bytes[3] - b'0') * 10 + (bytes[4] - b'0');
    if hour > 23 || minute > 59 {
        return Err(invalid_input(
            "invalid_time_of_day",
            format!("timeOfDay {trimmed:?} out of range (00:00..23:59)"),
        ));
    }
    Ok((hour, minute))
}

/// Validates a strict `"YYYY-MM-DD"` calendar date string after trimming whitespace.
pub fn parse_skip_date(raw: &str) -> Result<String, AutomationError> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return Err(invalid_input(
            "invalid_skip_date",
            format!("skipDate {raw:?} must be in YYYY-MM-DD format"),
        ));
    }
    for idx in [0usize, 1, 2, 3, 5, 6, 8, 9] {
        if !bytes[idx].is_ascii_digit() {
            return Err(invalid_input(
                "invalid_skip_date",
                format!("skipDate {raw:?} must be in YYYY-MM-DD format"),
            ));
        }
    }
    let mut year = 0_i64;
    for &idx in &[0usize, 1, 2, 3] {
        year = year * 10 + i64::from(bytes[idx] - b'0');
    }
    let month = (bytes[5] - b'0') * 10 + (bytes[6] - b'0');
    let day = (bytes[8] - b'0') * 10 + (bytes[9] - b'0');
    let year_i32 = i32::try_from(year).map_err(|_| {
        invalid_input(
            "invalid_skip_date",
            format!("skipDate {raw:?} is not a valid calendar date"),
        )
    })?;
    let valid = (1..=12).contains(&month)
        && day >= 1
        && add_civil_days(year_i32, month, 1, i64::from(day) - 1) == (year_i32, month, day);
    if !valid {
        return Err(invalid_input(
            "invalid_skip_date",
            format!("skipDate {raw:?} is not a valid calendar date"),
        ));
    }
    Ok(trimmed.to_string())
}

fn normalize_times_of_day(
    raw: Vec<String>,
    fallback: &str,
) -> Result<Vec<String>, AutomationError> {
    let inputs = if raw.is_empty() && !fallback.trim().is_empty() {
        vec![fallback.to_string()]
    } else {
        raw
    };
    if inputs.is_empty() {
        return Err(invalid_input(
            "invalid_schedule",
            "timeOfDay must be in HH:MM format",
        ));
    }
    let mut seen = HashSet::with_capacity(inputs.len());
    let mut out = Vec::with_capacity(inputs.len());
    for entry in inputs {
        let (hour, minute) = parse_time_of_day(&entry)?;
        let formatted = format!("{hour:02}:{minute:02}");
        if seen.insert(formatted.clone()) {
            out.push(formatted);
        }
    }
    if out.len() > MAX_AUTOMATION_TIMES_OF_DAY {
        return Err(invalid_input(
            "invalid_schedule",
            format!("timesOfDay supports at most {MAX_AUTOMATION_TIMES_OF_DAY} times"),
        ));
    }
    out.sort();
    Ok(out)
}

fn normalize_run_ats(raw: Vec<i64>, fallback: Option<i64>) -> Result<Vec<i64>, AutomationError> {
    let inputs = if raw.is_empty() {
        fallback.map(|ts| vec![ts]).unwrap_or_default()
    } else {
        raw
    };
    if inputs.is_empty() {
        return Err(invalid_input(
            "invalid_schedule",
            "once schedule requires a non-zero runAt",
        ));
    }
    let mut seen = HashSet::with_capacity(inputs.len());
    let mut out = Vec::with_capacity(inputs.len());
    for ts in inputs {
        let second = ts.div_euclid(1_000);
        if !seen.insert(second) {
            continue;
        }
        out.push(second.saturating_mul(1_000));
    }
    if out.len() > MAX_AUTOMATION_RUN_ATS {
        return Err(invalid_input(
            "invalid_schedule",
            format!("once schedule supports at most {MAX_AUTOMATION_RUN_ATS} timestamps"),
        ));
    }
    out.sort_unstable();
    Ok(out)
}

fn normalize_days_of_month(raw: Vec<u8>) -> Result<Vec<u8>, AutomationError> {
    if raw.is_empty() {
        return Err(invalid_input(
            "invalid_schedule",
            "monthly schedule requires at least one dayOfMonth",
        ));
    }
    let mut seen = [false; 32];
    for day in raw {
        if !(1..=31).contains(&day) {
            return Err(invalid_input(
                "invalid_schedule",
                format!("dayOfMonth {day} must be between 1 and 31"),
            ));
        }
        seen[usize::from(day)] = true;
    }
    Ok((1..=31).filter(|d| seen[usize::from(*d)]).collect())
}

fn normalize_skip_weekdays(raw: Vec<u8>) -> Result<Vec<u8>, AutomationError> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen = [false; 7];
    for day in raw {
        if day > 6 {
            return Err(invalid_input(
                "invalid_schedule",
                format!("skipWeekday {day} must be between 0 and 6"),
            ));
        }
        seen[usize::from(day)] = true;
    }
    let out: Vec<u8> = (0..=6).filter(|d| seen[usize::from(*d)]).collect();
    if out.len() == 7 {
        return Err(invalid_input(
            "invalid_schedule",
            "skipWeekdays cannot exclude all 7 days of the week",
        ));
    }
    Ok(out)
}

fn normalize_skip_dates(raw: Vec<String>) -> Result<Vec<String>, AutomationError> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::with_capacity(raw.len());
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let parsed = parse_skip_date(&entry)?;
        if seen.insert(parsed.clone()) {
            out.push(parsed);
        }
    }
    if out.len() > MAX_AUTOMATION_SKIP_DATES {
        return Err(invalid_input(
            "invalid_schedule",
            format!("skipDates supports at most {MAX_AUTOMATION_SKIP_DATES} dates"),
        ));
    }
    out.sort();
    Ok(out)
}

fn normalize_weekdays(raw: Vec<u8>) -> Result<Vec<u8>, AutomationError> {
    if raw.is_empty() {
        return Err(invalid_input(
            "invalid_schedule",
            "weekly schedule requires at least one weekday",
        ));
    }
    let mut seen = [false; 7];
    for day in raw {
        if day > 6 {
            return Err(invalid_input(
                "invalid_schedule",
                format!("weekday {day} must be between 0 and 6"),
            ));
        }
        seen[usize::from(day)] = true;
    }
    Ok((0..=6).filter(|d| seen[usize::from(*d)]).collect())
}

/// Validates `sc` and strips fields belonging to inactive schedule kinds.
pub fn normalize_automation_schedule(
    sc: AutomationSchedule,
) -> Result<AutomationSchedule, AutomationError> {
    let mut out = AutomationSchedule {
        kind: sc.kind,
        ..Default::default()
    };
    match sc.kind {
        AutomationScheduleKind::Once => {
            let run_ats = normalize_run_ats(sc.run_ats_ms, sc.run_at_ms)?;
            let Some(first) = run_ats.first().copied() else {
                return Err(invalid_input(
                    "invalid_schedule",
                    "once schedule requires a non-zero runAt",
                ));
            };
            out.run_at_ms = Some(first);
            out.run_ats_ms = run_ats;
        }
        AutomationScheduleKind::Daily => {
            let times = normalize_times_of_day(sc.times_of_day, &sc.time_of_day)?;
            let skip_weekdays = normalize_skip_weekdays(sc.skip_weekdays)?;
            let skip_dates = normalize_skip_dates(sc.skip_dates)?;
            let Some(first) = times.first().cloned() else {
                return Err(invalid_input(
                    "invalid_schedule",
                    "timeOfDay must be in HH:MM format",
                ));
            };
            out.time_of_day = first;
            out.times_of_day = times;
            out.skip_weekdays = skip_weekdays;
            out.skip_dates = skip_dates;
        }
        AutomationScheduleKind::Weekly => {
            let times = normalize_times_of_day(sc.times_of_day, &sc.time_of_day)?;
            let weekdays = normalize_weekdays(sc.weekdays)?;
            let skip_dates = normalize_skip_dates(sc.skip_dates)?;
            let Some(first) = times.first().cloned() else {
                return Err(invalid_input(
                    "invalid_schedule",
                    "timeOfDay must be in HH:MM format",
                ));
            };
            out.time_of_day = first;
            out.times_of_day = times;
            out.weekdays = weekdays;
            out.skip_dates = skip_dates;
        }
        AutomationScheduleKind::Monthly => {
            let times = normalize_times_of_day(sc.times_of_day, &sc.time_of_day)?;
            let days_of_month = normalize_days_of_month(sc.days_of_month)?;
            let skip_weekdays = normalize_skip_weekdays(sc.skip_weekdays)?;
            let skip_dates = normalize_skip_dates(sc.skip_dates)?;
            let Some(first) = times.first().cloned() else {
                return Err(invalid_input(
                    "invalid_schedule",
                    "timeOfDay must be in HH:MM format",
                ));
            };
            out.time_of_day = first;
            out.times_of_day = times;
            out.days_of_month = days_of_month;
            out.skip_weekdays = skip_weekdays;
            out.skip_dates = skip_dates;
        }
        AutomationScheduleKind::Interval => {
            if sc.interval_minutes < 1 || sc.interval_minutes > MAX_AUTOMATION_INTERVAL_MINUTES {
                return Err(invalid_input(
                    "invalid_schedule",
                    format!(
                        "intervalMinutes must be between 1 and {MAX_AUTOMATION_INTERVAL_MINUTES}"
                    ),
                ));
            }
            let skip_weekdays = normalize_skip_weekdays(sc.skip_weekdays)?;
            let skip_dates = normalize_skip_dates(sc.skip_dates)?;
            out.interval_minutes = sc.interval_minutes;
            out.skip_weekdays = skip_weekdays;
            out.skip_dates = skip_dates;
        }
    }
    Ok(out)
}

/// Validates `act`, trims text fields, applies defaults, and clears inactive fields.
pub fn normalize_automation_action(
    act: AutomationAction,
    enforce_antigravity_only: bool,
) -> Result<AutomationAction, AutomationError> {
    if enforce_antigravity_only
        && let Some(agent) = act.agent_type.as_ref()
        && *agent != AgentType::Antigravity
    {
        return Err(unsupported_agent_error("action", agent));
    }

    let mut out = AutomationAction {
        kind: act.kind,
        workspace_path: act.workspace_path.trim().to_string(),
        project_name: act.project_name.trim().to_string(),
        node_id: act.node_id.trim().to_string(),
        agent_type: act.agent_type.clone(),
        ..Default::default()
    };

    match act.kind {
        AutomationActionKind::Session => {
            let mode = act.session_mode.unwrap_or(AutomationSessionMode::New);
            let prompt = act.prompt.trim().to_string();
            if prompt.is_empty() {
                return Err(invalid_input(
                    "invalid_action",
                    "session action requires a non-empty prompt",
                ));
            }
            out.session_mode = Some(mode);
            out.prompt = prompt;
            if mode == AutomationSessionMode::Existing {
                let session_id = act.session_id.trim().to_string();
                if session_id.is_empty() {
                    return Err(invalid_input(
                        "invalid_action",
                        "existing session mode requires sessionId",
                    ));
                }
                out.session_id = session_id;
            } else {
                let group_id = act.group_id.trim().to_string();
                if !group_id.is_empty() {
                    out.group_id = group_id;
                    out.group_name = act.group_name.trim().to_string();
                }
            }
        }
        AutomationActionKind::Workflow => {
            let template_id = act.template_id.trim().to_string();
            if template_id.is_empty() {
                return Err(invalid_input(
                    "invalid_action",
                    "workflow action requires templateId",
                ));
            }
            out.template_id = template_id;
            out.template_name = act.template_name.trim().to_string();
            out.input_title = act.input_title.trim().to_string();
            out.input_description = act.input_description.trim().to_string();
            let group_id = act.group_id.trim().to_string();
            if !group_id.is_empty() {
                out.group_id = group_id;
                out.group_name = act.group_name.trim().to_string();
            }
        }
        AutomationActionKind::Script => {
            out.script_id = act.script_id.trim().to_string();
            out.script_command = act.script_command.trim().to_string();
            out.script_timeout_secs = act
                .script_timeout_secs
                .map(crate::scripts::models::normalize_timeout_secs);
            if out.script_id.is_empty() && out.script_command.is_empty() {
                return Err(invalid_input(
                    "invalid_action",
                    "script action requires scriptId or scriptCommand",
                ));
            }
        }
    }

    if !act.follow_up_template_ids.is_empty() {
        let mut ids = Vec::with_capacity(act.follow_up_template_ids.len());
        let mut names = Vec::with_capacity(act.follow_up_template_ids.len());
        let mut has_any_name = false;
        for (i, raw_id) in act.follow_up_template_ids.iter().enumerate() {
            let trimmed_id = raw_id.trim();
            if trimmed_id.is_empty() {
                continue;
            }
            ids.push(trimmed_id.to_string());
            let trimmed_name = act
                .follow_up_template_names
                .get(i)
                .map(|name| name.trim())
                .unwrap_or_default();
            if !trimmed_name.is_empty() {
                has_any_name = true;
            }
            names.push(trimmed_name.to_string());
        }
        if ids.len() > MAX_AUTOMATION_FOLLOW_UP_TEMPLATES {
            return Err(invalid_input(
                "invalid_action",
                format!(
                    "followUpTemplateIds cannot exceed {MAX_AUTOMATION_FOLLOW_UP_TEMPLATES} templates"
                ),
            ));
        }
        if !ids.is_empty() {
            out.follow_up_template_ids = ids;
            if has_any_name {
                out.follow_up_template_names = names;
            }
        }
    }

    if !act.follow_up_steps.is_empty() {
        if act.follow_up_steps.len() > MAX_AUTOMATION_FOLLOW_UP_STEPS {
            return Err(invalid_input(
                "invalid_action",
                format!("followUpSteps cannot exceed {MAX_AUTOMATION_FOLLOW_UP_STEPS} steps"),
            ));
        }
        let mut steps = Vec::with_capacity(act.follow_up_steps.len());
        for (i, raw) in act.follow_up_steps.iter().enumerate() {
            let mut step = WorkflowStepSpec {
                id: raw.id.trim().to_string(),
                title: raw.title.trim().to_string(),
                kind: raw.kind,
                ..Default::default()
            };
            match raw.kind {
                WorkflowStepKind::AgentPrompt => {
                    if enforce_antigravity_only
                        && let Some(agent) = raw.agent_type.as_ref()
                        && *agent != AgentType::Antigravity
                    {
                        let context = format!("followUpSteps[{i}]");
                        return Err(unsupported_agent_error(&context, agent));
                    }
                    let prompt = raw.prompt.trim().to_string();
                    if prompt.is_empty() {
                        return Err(invalid_input(
                            "invalid_action",
                            format!("followUpSteps[{i}]: agent_prompt requires a non-empty prompt"),
                        ));
                    }
                    let mode = raw.session_mode.unwrap_or(WorkflowSessionMode::Continue);
                    if mode == WorkflowSessionMode::Existing {
                        let target_id = raw.target_session_id.trim().to_string();
                        if target_id.is_empty() {
                            return Err(invalid_input(
                                "invalid_action",
                                format!(
                                    "followUpSteps[{i}]: existing sessionMode requires targetSessionId"
                                ),
                            ));
                        }
                        step.target_session_id = target_id;
                    }
                    step.prompt = prompt;
                    step.session_mode = Some(mode);
                    step.agent_type = raw.agent_type.clone();
                }
                WorkflowStepKind::Checkpoint => {
                    if step.title.is_empty() {
                        step.title = "Waiting for approval".to_string();
                    }
                }
                WorkflowStepKind::UpdateTaskStatus => {
                    return Err(invalid_input(
                        "invalid_action",
                        format!(
                            "followUpSteps[{i}]: update_task_status is not supported on automation jobs"
                        ),
                    ));
                }
                WorkflowStepKind::EvaluateResult => {
                    return Err(invalid_input(
                        "invalid_action",
                        format!(
                            "followUpSteps[{i}]: evaluate_result is not supported on automation jobs"
                        ),
                    ));
                }
                WorkflowStepKind::RunScript => {
                    step.script_id = raw.script_id.trim().to_string();
                    step.script_command = raw.script_command.trim().to_string();
                    step.script_timeout_secs = raw
                        .script_timeout_secs
                        .map(crate::scripts::models::normalize_timeout_secs);
                    if step.script_id.is_empty() && step.script_command.is_empty() {
                        return Err(invalid_input(
                            "invalid_action",
                            format!(
                                "followUpSteps[{i}]: run_script requires scriptId or scriptCommand"
                            ),
                        ));
                    }
                }
            }
            steps.push(step);
        }
        if !steps.is_empty() {
            out.follow_up_steps = steps;
        }
    }

    Ok(out)
}

/// Formats a new session/workflow-run title from `job`, appending a local timestamp suffix
/// and truncating the job name so the total stays within `max_chars` Unicode scalar values.
pub fn format_automation_run_title(
    job: &AutomationJob,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    max_chars: usize,
) -> String {
    if !job.should_append_title_timestamp() {
        return String::new();
    }
    let base = job.name.trim();
    if base.is_empty() {
        return String::new();
    }
    let suffix = format!(" · {month:02}/{day:02} {hour:02}:{minute:02}");
    let suffix_chars = suffix.chars().count();
    let max_base = max_chars.saturating_sub(suffix_chars);
    if max_base < 1 {
        return suffix.trim().to_string();
    }
    let truncated = truncate_chars(base, max_base);
    let trimmed_base = truncated.trim();
    format!("{trimmed_base}{suffix}")
}

/// Generates a unique `<prefix>-<now_ms_hex>-<seq>` automation identifier.
pub fn generate_automation_id(prefix: &str, now_ms: i64) -> String {
    let seq = AUTOMATION_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = u64::try_from(now_ms.max(0)).unwrap_or(0);
    format!("{prefix}-{ts:x}-{seq}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::AutomationError;
    use crate::models::AgentType;
    use crate::time_parse::parse_rfc3339_to_millis;
    use crate::workflow::{
        MAX_WORKFLOW_NAME_CHARS, MAX_WORKFLOW_SESSION_TITLE_CHARS, WorkflowSessionMode,
        WorkflowStepKind, WorkflowStepSpec, truncate_chars,
    };

    #[test]
    fn deserializes_go_rfc3339_and_agent_desk_epoch_ms_automation_job() {
        let go_json = r#"{
            "id": "aut-legacy-1",
            "name": "Morning Review",
            "enabled": true,
            "autoApprove": true,
            "titleTimestamp": null,
            "triggerKind": "schedule",
            "schedule": {
                "kind": "once",
                "runAt": "2026-12-17T09:30:00+07:00",
                "runAts": ["2026-12-17T09:30:00+07:00", "2026-12-18T09:30:00Z"],
                "timeOfDay": "",
                "weekdays": null
            },
            "action": {
                "kind": "session",
                "workspacePath": "/tmp/ws",
                "projectName": "ws",
                "nodeId": "local",
                "agentType": "",
                "sessionMode": "new",
                "prompt": "Check repo",
                "followUpSteps": []
            },
            "nextRunAt": "2026-12-17T02:30:00Z",
            "lastRunAt": "2026-12-16T02:30:00Z",
            "lastRunId": "aur-1",
            "lastRunStatus": "triggered",
            "lastRunMessage": "ok",
            "lastSessionId": "sess-1",
            "lastWorkflowRunId": "",
            "createdAt": "2026-12-10T08:00:00Z",
            "updatedAt": "2026-12-10T09:00:00Z"
        }"#;

        let job: AutomationJob = serde_json::from_str(go_json).expect("decode Go job JSON");
        let run_at = parse_rfc3339_to_millis("2026-12-17T09:30:00+07:00").unwrap();
        let run_at_2 = parse_rfc3339_to_millis("2026-12-18T09:30:00Z").unwrap();
        let next_run = parse_rfc3339_to_millis("2026-12-17T02:30:00Z").unwrap();
        let last_run = parse_rfc3339_to_millis("2026-12-16T02:30:00Z").unwrap();
        let created = parse_rfc3339_to_millis("2026-12-10T08:00:00Z").unwrap();
        let updated = parse_rfc3339_to_millis("2026-12-10T09:00:00Z").unwrap();

        assert_eq!(job.id, "aut-legacy-1");
        assert_eq!(job.name, "Morning Review");
        assert!(job.enabled);
        assert!(job.auto_approve);
        assert_eq!(job.title_timestamp, None);
        assert!(job.should_append_title_timestamp());
        assert_eq!(job.trigger_kind, AutomationTriggerKind::Schedule);
        assert_eq!(job.schedule.kind, AutomationScheduleKind::Once);
        assert_eq!(job.schedule.run_at_ms, Some(run_at));
        assert_eq!(job.schedule.run_ats_ms, vec![run_at, run_at_2]);
        assert_eq!(job.action.kind, AutomationActionKind::Session);
        assert_eq!(job.action.agent_type, None);
        assert_eq!(job.action.session_mode, Some(AutomationSessionMode::New));
        assert_eq!(job.action.prompt, "Check repo");
        assert_eq!(job.next_run_at_ms, Some(next_run));
        assert_eq!(job.last_run_at_ms, Some(last_run));
        assert_eq!(job.last_run_id, "aur-1");
        assert_eq!(job.last_run_status, Some(AutomationRunStatus::Triggered));
        assert_eq!(job.last_run_message, "ok");
        assert_eq!(job.last_session_id, "sess-1");
        assert_eq!(job.last_workflow_run_id, "");
        assert_eq!(job.created_at_ms, created);
        assert_eq!(job.updated_at_ms, updated);
        assert!(!job.imported_from_hub);

        let value = serde_json::to_value(&job).expect("serialize job");
        assert_eq!(value["nextRunAt"].as_i64(), Some(next_run));
        assert_eq!(value["lastRunAt"].as_i64(), Some(last_run));
        assert_eq!(value["createdAt"].as_i64(), Some(created));
        assert_eq!(value["updatedAt"].as_i64(), Some(updated));
        assert_eq!(value["schedule"]["runAt"].as_i64(), Some(run_at));
        assert_eq!(
            value["schedule"]["runAts"][0].as_i64(),
            Some(run_at),
            "runAts must serialize as epoch milliseconds"
        );
        assert_eq!(
            value["action"]["sessionMode"].as_str(),
            Some("new"),
            "enums must use snake_case wire values"
        );
        assert!(value.get("importedFromHub").is_none());
        assert!(value["id"].is_string());

        let roundtripped: AutomationJob = serde_json::from_value(value).expect("round-trip job");
        assert_eq!(roundtripped, job);

        let ms_json = r#"{
            "id": "aut-ms",
            "name": "Epoch job",
            "schedule": {
                "kind": "once",
                "runAts": [1796815800, 1796815800123, "2026-12-09T11:30:01Z"],
                "runAt": null
            },
            "action": {
                "kind": "workflow",
                "templateId": "wft-1",
                "agentType": "opencode",
                "sessionMode": ""
            },
            "nextRunAt": 1796815800123,
            "createdAt": 1796815800,
            "updatedAt": 1796815800000
        }"#;
        let ms_job: AutomationJob = serde_json::from_str(ms_json).expect("decode epoch ms job");
        assert_eq!(ms_job.schedule.run_at_ms, None);
        assert_eq!(
            ms_job.schedule.run_ats_ms,
            vec![1_796_815_800_000, 1_796_815_800_123, 1_796_815_801_000]
        );
        assert_eq!(ms_job.action.agent_type, Some(AgentType::OpenCode));
        assert_eq!(ms_job.action.session_mode, None);
        assert_eq!(ms_job.next_run_at_ms, Some(1_796_815_800_123));
        assert_eq!(ms_job.created_at_ms, 1_796_815_800_000);
        assert_eq!(ms_job.updated_at_ms, 1_796_815_800_000);

        let null_run_ats: AutomationSchedule =
            serde_json::from_str(r#"{"kind":"daily","timesOfDay":["07:00"],"runAts":null}"#)
                .expect("null runAts accepted");
        assert!(null_run_ats.run_ats_ms.is_empty());

        let run: AutomationRun = serde_json::from_str(
            r#"{
                "id": "aur-9",
                "jobId": "aut-ms",
                "jobName": "Epoch job",
                "triggerSource": "manual",
                "scheduledFor": "2026-12-09T11:30:00Z",
                "status": "dispatching",
                "actionKind": "workflow",
                "projectName": "agent-desk",
                "startedAt": "2026-12-09T11:30:00Z",
                "finishedAt": null
            }"#,
        )
        .expect("decode run");
        assert_eq!(run.trigger_source, AutomationTriggerSource::Manual);
        assert_eq!(run.status, AutomationRunStatus::Dispatching);
        assert_eq!(run.scheduled_for_ms, Some(1_796_815_800_000));
        assert_eq!(run.started_at_ms, 1_796_815_800_000);
        assert_eq!(run.finished_at_ms, None);
        let run_value = serde_json::to_value(&run).expect("serialize run");
        assert_eq!(run_value["jobId"], "aut-ms");
        assert_eq!(run_value["triggerSource"], "manual");
        assert_eq!(run_value["scheduledFor"].as_i64(), Some(1_796_815_800_000));
    }

    #[test]
    fn normalizes_all_five_schedule_kinds_and_strips_inactive_fields() {
        assert_eq!(
            parse_time_of_day(" 07:05 ").expect("valid timeOfDay"),
            (7, 5)
        );
        assert_eq!(
            parse_time_of_day("23:59").expect("valid timeOfDay"),
            (23, 59)
        );
        for bad in ["", "7:00", "07:0", "24:00", "00:60", "07.05", "ab:cd"] {
            assert!(
                parse_time_of_day(bad).is_err(),
                "expected invalid timeOfDay {bad:?}"
            );
        }

        assert_eq!(
            parse_skip_date(" 2024-02-29 ").expect("valid leap-day skipDate"),
            "2024-02-29"
        );
        for bad in ["2026-02-29", "2026-02-30", "2026-12-7", "not-a-date"] {
            assert!(
                parse_skip_date(bad).is_err(),
                "expected invalid skipDate {bad:?}"
            );
        }

        // Once: dedupe by second, truncate sub-seconds, sort ascending, sync runAt.
        let t1 = 1_796_815_800_200_i64;
        let t1_floor = 1_796_815_800_000_i64;
        let t2 = 1_796_815_860_000_i64;
        let once = normalize_automation_schedule(AutomationSchedule {
            kind: AutomationScheduleKind::Once,
            run_at_ms: Some(t2),
            run_ats_ms: vec![t2, t1, t1 + 700, t1_floor],
            time_of_day: "07:00".to_string(),
            times_of_day: vec!["07:00".to_string()],
            weekdays: vec![1],
            days_of_month: vec![15],
            interval_minutes: 30,
            skip_weekdays: vec![0],
            skip_dates: vec!["2026-12-25".to_string()],
        })
        .expect("normalize once");
        assert_eq!(
            once,
            AutomationSchedule {
                kind: AutomationScheduleKind::Once,
                run_at_ms: Some(t1_floor),
                run_ats_ms: vec![t1_floor, t2],
                ..Default::default()
            }
        );

        let once_fallback = normalize_automation_schedule(AutomationSchedule {
            kind: AutomationScheduleKind::Once,
            run_at_ms: Some(t1),
            ..Default::default()
        })
        .expect("once legacy runAt fallback");
        assert_eq!(once_fallback.run_at_ms, Some(t1_floor));
        assert_eq!(once_fallback.run_ats_ms, vec![t1_floor]);

        let too_many_run_ats: Vec<i64> = (0..(MAX_AUTOMATION_RUN_ATS + 1) as i64)
            .map(|i| t1_floor + i * 60_000)
            .collect();
        assert!(matches!(
            normalize_automation_schedule(AutomationSchedule {
                kind: AutomationScheduleKind::Once,
                run_ats_ms: too_many_run_ats,
                ..Default::default()
            }),
            Err(AutomationError::InvalidInput { .. })
        ));
        assert!(matches!(
            normalize_automation_schedule(AutomationSchedule {
                kind: AutomationScheduleKind::Once,
                ..Default::default()
            }),
            Err(AutomationError::InvalidInput { .. })
        ));

        // Daily: normalize times and skip lists, strip inactive fields.
        let daily = normalize_automation_schedule(AutomationSchedule {
            kind: AutomationScheduleKind::Daily,
            run_at_ms: Some(t1),
            run_ats_ms: vec![t2],
            time_of_day: " 07:05 ".to_string(),
            times_of_day: Vec::new(),
            weekdays: vec![1, 2],
            days_of_month: vec![15],
            interval_minutes: 15,
            skip_weekdays: vec![6, 0, 6],
            skip_dates: vec![
                "2027-01-01".to_string(),
                " 2026-12-25 ".to_string(),
                "2026-12-25".to_string(),
            ],
        })
        .expect("normalize daily");
        assert_eq!(
            daily,
            AutomationSchedule {
                kind: AutomationScheduleKind::Daily,
                time_of_day: "07:05".to_string(),
                times_of_day: vec!["07:05".to_string()],
                skip_weekdays: vec![0, 6],
                skip_dates: vec!["2026-12-25".to_string(), "2027-01-01".to_string()],
                ..Default::default()
            }
        );

        let daily_multi = normalize_automation_schedule(AutomationSchedule {
            kind: AutomationScheduleKind::Daily,
            times_of_day: vec![
                "18:30".to_string(),
                " 07:00 ".to_string(),
                "13:00".to_string(),
                "07:00".to_string(),
            ],
            ..Default::default()
        })
        .expect("normalize multi-time daily");
        assert_eq!(daily_multi.time_of_day, "07:00");
        assert_eq!(
            daily_multi.times_of_day,
            vec![
                "07:00".to_string(),
                "13:00".to_string(),
                "18:30".to_string()
            ]
        );

        let too_many_times: Vec<String> = (0..=MAX_AUTOMATION_TIMES_OF_DAY)
            .map(|i| format!("{:02}:00", i))
            .collect();
        assert!(matches!(
            normalize_automation_schedule(AutomationSchedule {
                kind: AutomationScheduleKind::Daily,
                times_of_day: too_many_times,
                ..Default::default()
            }),
            Err(AutomationError::InvalidInput { .. })
        ));
        assert!(matches!(
            normalize_automation_schedule(AutomationSchedule {
                kind: AutomationScheduleKind::Daily,
                time_of_day: "07:00".to_string(),
                skip_weekdays: vec![0, 1, 2, 3, 4, 5, 6],
                ..Default::default()
            }),
            Err(AutomationError::InvalidInput { .. })
        ));
        assert!(matches!(
            normalize_automation_schedule(AutomationSchedule {
                kind: AutomationScheduleKind::Daily,
                time_of_day: "07:00".to_string(),
                skip_weekdays: vec![7],
                ..Default::default()
            }),
            Err(AutomationError::InvalidInput { .. })
        ));
        assert!(matches!(
            normalize_automation_schedule(AutomationSchedule {
                kind: AutomationScheduleKind::Daily,
                time_of_day: "07:00".to_string(),
                skip_dates: vec!["2026-02-29".to_string()],
                ..Default::default()
            }),
            Err(AutomationError::InvalidInput { .. })
        ));
        let too_many_skip_dates: Vec<String> = (0..=MAX_AUTOMATION_SKIP_DATES as i64)
            .map(|i| {
                let (y, m, d) = crate::time_parse::add_civil_days(2026, 1, 1, i);
                format!("{y:04}-{m:02}-{d:02}")
            })
            .collect();
        assert!(matches!(
            normalize_automation_schedule(AutomationSchedule {
                kind: AutomationScheduleKind::Daily,
                time_of_day: "07:00".to_string(),
                skip_dates: too_many_skip_dates,
                ..Default::default()
            }),
            Err(AutomationError::InvalidInput { .. })
        ));

        // Weekly: normalize weekdays, keep skipDates, strip skipWeekdays.
        let weekly = normalize_automation_schedule(AutomationSchedule {
            kind: AutomationScheduleKind::Weekly,
            run_at_ms: Some(t1),
            time_of_day: " 08:30 ".to_string(),
            weekdays: vec![5, 1, 5, 0],
            interval_minutes: 60,
            skip_weekdays: vec![0, 6],
            skip_dates: vec!["2026-12-25".to_string()],
            ..Default::default()
        })
        .expect("normalize weekly");
        assert_eq!(
            weekly,
            AutomationSchedule {
                kind: AutomationScheduleKind::Weekly,
                time_of_day: "08:30".to_string(),
                times_of_day: vec!["08:30".to_string()],
                weekdays: vec![0, 1, 5],
                skip_dates: vec!["2026-12-25".to_string()],
                ..Default::default()
            }
        );
        for weekdays in [vec![], vec![7]] {
            assert!(matches!(
                normalize_automation_schedule(AutomationSchedule {
                    kind: AutomationScheduleKind::Weekly,
                    time_of_day: "07:00".to_string(),
                    weekdays,
                    ..Default::default()
                }),
                Err(AutomationError::InvalidInput { .. })
            ));
        }

        // Monthly: requires daysOfMonth 1..=31.
        let monthly = normalize_automation_schedule(AutomationSchedule {
            kind: AutomationScheduleKind::Monthly,
            run_at_ms: Some(t1),
            time_of_day: "18:00".to_string(),
            times_of_day: vec!["18:00".to_string(), "07:00".to_string()],
            weekdays: vec![1],
            days_of_month: vec![15, 1, 31, 15],
            interval_minutes: 5,
            skip_weekdays: vec![0],
            skip_dates: vec!["2026-12-15".to_string()],
            ..Default::default()
        })
        .expect("normalize monthly");
        assert_eq!(
            monthly,
            AutomationSchedule {
                kind: AutomationScheduleKind::Monthly,
                time_of_day: "07:00".to_string(),
                times_of_day: vec!["07:00".to_string(), "18:00".to_string()],
                days_of_month: vec![1, 15, 31],
                skip_weekdays: vec![0],
                skip_dates: vec!["2026-12-15".to_string()],
                ..Default::default()
            }
        );
        for days_of_month in [vec![], vec![0], vec![32]] {
            assert!(matches!(
                normalize_automation_schedule(AutomationSchedule {
                    kind: AutomationScheduleKind::Monthly,
                    time_of_day: "07:00".to_string(),
                    days_of_month,
                    ..Default::default()
                }),
                Err(AutomationError::InvalidInput { .. })
            ));
        }

        // Interval: 1..=43_200 minutes, strips other fields.
        for mins in [1_u32, MAX_AUTOMATION_INTERVAL_MINUTES] {
            let interval = normalize_automation_schedule(AutomationSchedule {
                kind: AutomationScheduleKind::Interval,
                run_at_ms: Some(t1),
                time_of_day: "07:00".to_string(),
                weekdays: vec![1],
                interval_minutes: mins,
                skip_weekdays: vec![6],
                skip_dates: vec!["2026-12-25".to_string()],
                ..Default::default()
            })
            .expect("normalize interval");
            assert_eq!(
                interval,
                AutomationSchedule {
                    kind: AutomationScheduleKind::Interval,
                    interval_minutes: mins,
                    skip_weekdays: vec![6],
                    skip_dates: vec!["2026-12-25".to_string()],
                    ..Default::default()
                }
            );
        }
        for mins in [0_u32, MAX_AUTOMATION_INTERVAL_MINUTES + 1] {
            assert!(matches!(
                normalize_automation_schedule(AutomationSchedule {
                    kind: AutomationScheduleKind::Interval,
                    interval_minutes: mins,
                    ..Default::default()
                }),
                Err(AutomationError::InvalidInput { .. })
            ));
        }
    }

    #[test]
    fn normalizes_session_and_workflow_actions_and_enforces_antigravity_only() {
        let session_new = normalize_automation_action(
            AutomationAction {
                kind: AutomationActionKind::Session,
                workspace_path: " /tmp/ws ".to_string(),
                project_name: " proj ".to_string(),
                node_id: " node-1 ".to_string(),
                agent_type: Some(AgentType::Antigravity),
                prompt: " check status ".to_string(),
                template_id: "wft-stale".to_string(),
                template_name: "stale name".to_string(),
                input_title: "stale title".to_string(),
                input_description: "stale desc".to_string(),
                session_id: "sess-stale".to_string(),
                group_id: " grp-1 ".to_string(),
                group_name: " Ops ".to_string(),
                ..Default::default()
            },
            true,
        )
        .expect("normalize session new");
        assert_eq!(
            session_new,
            AutomationAction {
                kind: AutomationActionKind::Session,
                workspace_path: "/tmp/ws".to_string(),
                project_name: "proj".to_string(),
                node_id: "node-1".to_string(),
                agent_type: Some(AgentType::Antigravity),
                session_mode: Some(AutomationSessionMode::New),
                prompt: "check status".to_string(),
                group_id: "grp-1".to_string(),
                group_name: "Ops".to_string(),
                ..Default::default()
            }
        );

        let session_existing = normalize_automation_action(
            AutomationAction {
                kind: AutomationActionKind::Session,
                session_mode: Some(AutomationSessionMode::Existing),
                session_id: " sess-1 ".to_string(),
                prompt: " follow up ".to_string(),
                template_id: "wft-stale".to_string(),
                group_id: "grp-1".to_string(),
                group_name: "Stale".to_string(),
                ..Default::default()
            },
            true,
        )
        .expect("normalize session existing");
        assert_eq!(
            session_existing,
            AutomationAction {
                kind: AutomationActionKind::Session,
                session_mode: Some(AutomationSessionMode::Existing),
                session_id: "sess-1".to_string(),
                prompt: "follow up".to_string(),
                ..Default::default()
            }
        );

        let workflow = normalize_automation_action(
            AutomationAction {
                kind: AutomationActionKind::Workflow,
                template_id: " wft-1 ".to_string(),
                template_name: " Daily Check ".to_string(),
                workspace_path: " /tmp/ws ".to_string(),
                project_name: " ws ".to_string(),
                node_id: " local ".to_string(),
                agent_type: Some(AgentType::OpenCode),
                input_title: " Title ".to_string(),
                input_description: " Desc ".to_string(),
                prompt: "stale prompt".to_string(),
                session_id: "sess-stale".to_string(),
                session_mode: Some(AutomationSessionMode::Existing),
                group_id: " grp-wf ".to_string(),
                group_name: " Release ".to_string(),
                ..Default::default()
            },
            false,
        )
        .expect("workflow allows non-antigravity when enforcement is off");
        assert_eq!(
            workflow,
            AutomationAction {
                kind: AutomationActionKind::Workflow,
                workspace_path: "/tmp/ws".to_string(),
                project_name: "ws".to_string(),
                node_id: "local".to_string(),
                agent_type: Some(AgentType::OpenCode),
                template_id: "wft-1".to_string(),
                template_name: "Daily Check".to_string(),
                input_title: "Title".to_string(),
                input_description: "Desc".to_string(),
                group_id: "grp-wf".to_string(),
                group_name: "Release".to_string(),
                ..Default::default()
            }
        );

        // Invalid actions.
        for bad in [
            AutomationAction {
                kind: AutomationActionKind::Session,
                prompt: "   ".to_string(),
                ..Default::default()
            },
            AutomationAction {
                kind: AutomationActionKind::Session,
                session_mode: Some(AutomationSessionMode::Existing),
                prompt: "hi".to_string(),
                ..Default::default()
            },
            AutomationAction {
                kind: AutomationActionKind::Session,
                session_mode: Some(AutomationSessionMode::Existing),
                session_id: "   ".to_string(),
                prompt: "hi".to_string(),
                ..Default::default()
            },
            AutomationAction {
                kind: AutomationActionKind::Workflow,
                template_id: "   ".to_string(),
                ..Default::default()
            },
            AutomationAction {
                kind: AutomationActionKind::Session,
                workspace_path: "/tmp/ws".to_string(),
                prompt: "Main".to_string(),
                follow_up_steps: vec![WorkflowStepSpec {
                    kind: WorkflowStepKind::UpdateTaskStatus,
                    target_status: "done".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            AutomationAction {
                kind: AutomationActionKind::Session,
                workspace_path: "/tmp/ws".to_string(),
                prompt: "Main".to_string(),
                follow_up_steps: vec![WorkflowStepSpec {
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "   ".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            AutomationAction {
                kind: AutomationActionKind::Session,
                workspace_path: "/tmp/ws".to_string(),
                prompt: "Main".to_string(),
                follow_up_steps: vec![WorkflowStepSpec {
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "Continue".to_string(),
                    session_mode: Some(WorkflowSessionMode::Existing),
                    target_session_id: "  ".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ] {
            let err = normalize_automation_action(bad, true)
                .expect_err("expected invalid automation action");
            assert!(matches!(err, AutomationError::InvalidInput { .. }));
        }

        // Follow-up template alignment and max 5.
        let with_follow_ups = normalize_automation_action(
            AutomationAction {
                kind: AutomationActionKind::Session,
                prompt: "Check repo".to_string(),
                follow_up_template_ids: vec![
                    "  wft-b ".to_string(),
                    String::new(),
                    "   ".to_string(),
                    "wft-b".to_string(),
                ],
                follow_up_template_names: vec![
                    " Review ".to_string(),
                    "ignored".to_string(),
                    "ignored2".to_string(),
                    " Review 2 ".to_string(),
                ],
                follow_up_steps: vec![
                    WorkflowStepSpec {
                        title: "  Review  ".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "  Check diff  ".to_string(),
                        agent_type: Some(AgentType::Antigravity),
                        ..Default::default()
                    },
                    WorkflowStepSpec {
                        title: "  Wait  ".to_string(),
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    },
                    WorkflowStepSpec {
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            true,
        )
        .expect("normalize follow-ups");
        assert_eq!(
            with_follow_ups.follow_up_template_ids,
            vec!["wft-b", "wft-b"]
        );
        assert_eq!(
            with_follow_ups.follow_up_template_names,
            vec!["Review", "Review 2"]
        );
        assert_eq!(with_follow_ups.follow_up_steps.len(), 3);
        assert_eq!(with_follow_ups.follow_up_steps[0].title, "Review");
        assert_eq!(with_follow_ups.follow_up_steps[0].prompt, "Check diff");
        assert_eq!(
            with_follow_ups.follow_up_steps[0].session_mode,
            Some(WorkflowSessionMode::Continue)
        );
        assert_eq!(with_follow_ups.follow_up_steps[1].title, "Wait");
        assert_eq!(
            with_follow_ups.follow_up_steps[2].title,
            "Waiting for approval"
        );

        let too_many_templates = normalize_automation_action(
            AutomationAction {
                kind: AutomationActionKind::Workflow,
                template_id: "wft-a".to_string(),
                follow_up_template_ids: (0..=MAX_AUTOMATION_FOLLOW_UP_TEMPLATES)
                    .map(|i| format!("w{i}"))
                    .collect(),
                ..Default::default()
            },
            true,
        );
        assert!(matches!(
            too_many_templates,
            Err(AutomationError::InvalidInput { .. })
        ));
        let too_many_steps = normalize_automation_action(
            AutomationAction {
                kind: AutomationActionKind::Workflow,
                template_id: "wft-a".to_string(),
                follow_up_steps: (0..=MAX_AUTOMATION_FOLLOW_UP_STEPS)
                    .map(|_| WorkflowStepSpec {
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            true,
        );
        assert!(matches!(
            too_many_steps,
            Err(AutomationError::InvalidInput { .. })
        ));

        // Antigravity-only enforcement on action and follow-up steps.
        let opencode_action = AutomationAction {
            kind: AutomationActionKind::Session,
            workspace_path: "/tmp/ws".to_string(),
            agent_type: Some(AgentType::OpenCode),
            prompt: "Check".to_string(),
            ..Default::default()
        };
        let err = normalize_automation_action(opencode_action.clone(), true)
            .expect_err("OpenCode rejected when enforcing antigravity");
        assert!(matches!(err, AutomationError::InvalidInput { .. }));
        assert_eq!(err.code(), Some("unsupported_agent"));
        let allowed = normalize_automation_action(opencode_action, false)
            .expect("OpenCode allowed when enforcement disabled");
        assert_eq!(allowed.agent_type, Some(AgentType::OpenCode));

        let opencode_step = AutomationAction {
            kind: AutomationActionKind::Session,
            workspace_path: "/tmp/ws".to_string(),
            prompt: "Check".to_string(),
            follow_up_steps: vec![WorkflowStepSpec {
                kind: WorkflowStepKind::AgentPrompt,
                prompt: "Review".to_string(),
                agent_type: Some(AgentType::OpenCode),
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = normalize_automation_action(opencode_step.clone(), true)
            .expect_err("OpenCode follow-up step rejected when enforcing antigravity");
        assert_eq!(err.code(), Some("unsupported_agent"));
        assert!(normalize_automation_action(opencode_step, false).is_ok());
    }

    #[test]
    fn formats_automation_run_title_respecting_max_chars_for_workflow_and_session() {
        let base = truncate_chars(
            &"Kiểm tra tiến độ dự án hằng ngày và tổng hợp báo cáo công việc ".repeat(4),
            120,
        );
        assert_eq!(base.chars().count(), 120);

        let job = AutomationJob {
            name: base.clone(),
            title_timestamp: None,
            ..Default::default()
        };
        assert!(job.should_append_title_timestamp());

        let workflow_title =
            format_automation_run_title(&job, 12, 17, 9, 30, MAX_WORKFLOW_NAME_CHARS);
        assert_eq!(MAX_WORKFLOW_NAME_CHARS, 120);
        assert!(
            workflow_title.chars().count() <= MAX_WORKFLOW_NAME_CHARS,
            "workflow run title must stay within 120 chars, got {}",
            workflow_title.chars().count()
        );
        assert_eq!(workflow_title.chars().count(), MAX_WORKFLOW_NAME_CHARS);
        assert!(workflow_title.ends_with(" · 12/17 09:30"));
        assert_eq!(
            workflow_title,
            format!(
                "{} · 12/17 09:30",
                truncate_chars(
                    &base,
                    MAX_WORKFLOW_NAME_CHARS - " · 12/17 09:30".chars().count()
                )
            )
        );

        let session_title =
            format_automation_run_title(&job, 12, 17, 9, 30, MAX_WORKFLOW_SESSION_TITLE_CHARS);
        assert_eq!(MAX_WORKFLOW_SESSION_TITLE_CHARS, 200);
        assert!(session_title.chars().count() <= MAX_WORKFLOW_SESSION_TITLE_CHARS);
        assert!(session_title.ends_with(" · 12/17 09:30"));
        assert_eq!(session_title, format!("{base} · 12/17 09:30"));

        let padded = format_automation_run_title(&job, 1, 2, 3, 4, MAX_WORKFLOW_NAME_CHARS);
        assert!(padded.ends_with(" · 01/02 03:04"));

        let with_timestamp_true = AutomationJob {
            title_timestamp: Some(true),
            ..job.clone()
        };
        assert_eq!(
            format_automation_run_title(
                &with_timestamp_true,
                12,
                17,
                9,
                30,
                MAX_WORKFLOW_NAME_CHARS
            ),
            workflow_title
        );

        let disabled = AutomationJob {
            title_timestamp: Some(false),
            ..job.clone()
        };
        assert_eq!(
            format_automation_run_title(&disabled, 12, 17, 9, 30, MAX_WORKFLOW_NAME_CHARS),
            ""
        );

        let blank = AutomationJob {
            name: "   ".to_string(),
            ..Default::default()
        };
        assert_eq!(
            format_automation_run_title(&blank, 12, 17, 9, 30, MAX_WORKFLOW_NAME_CHARS),
            ""
        );
    }

    #[test]
    fn generates_unique_automation_ids_and_maps_error_codes() {
        let id1 = generate_automation_id("aut", 1_796_815_800_000);
        let id2 = generate_automation_id("aut", 1_796_815_800_000);
        assert!(id1.starts_with("aut-1a25a9146c0-"));
        assert_ne!(id1, id2);
        let run_id = generate_automation_id("aur", 0);
        assert!(run_id.starts_with("aur-0-"));

        let err = AutomationError::InvalidInput {
            code: "unsupported_agent",
            message: "nope".to_string(),
        };
        assert_eq!(err.code(), Some("unsupported_agent"));
        assert_eq!(err.to_string(), "nope");
        let conflict = AutomationError::Conflict {
            code: "in_flight",
            message: "busy".to_string(),
        };
        assert_eq!(conflict.code(), Some("in_flight"));
        let unavailable = AutomationError::RunnerUnavailable("offline".to_string());
        assert_eq!(unavailable.code(), None);
    }

    #[test]
    fn script_action_wire_format_legacy_compat_and_validation() {
        assert_eq!(AutomationActionKind::Script.as_str(), "script");
        let serialized = serde_json::to_string(&AutomationActionKind::Script).unwrap();
        assert_eq!(serialized, "\"script\"");
        let deserialized: AutomationActionKind = serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized, AutomationActionKind::Script);

        let legacy: AutomationAction =
            serde_json::from_str(r#"{"kind":"session","prompt":"hello"}"#).unwrap();
        assert!(legacy.script_id.is_empty());
        assert!(legacy.script_command.is_empty());
        assert!(legacy.script_timeout_secs.is_none());

        let missing_cmd = AutomationAction {
            kind: AutomationActionKind::Script,
            workspace_path: "/repo/demo".to_string(),
            ..Default::default()
        };
        assert!(normalize_automation_action(missing_cmd, false).is_err());

        let valid = AutomationAction {
            kind: AutomationActionKind::Script,
            workspace_path: "/repo/demo".to_string(),
            script_command: "  echo ok  ".to_string(),
            script_timeout_secs: Some(0),
            ..Default::default()
        };
        let normalized = normalize_automation_action(valid, false).unwrap();
        assert_eq!(normalized.script_command, "echo ok");
        assert_eq!(normalized.script_timeout_secs, Some(60));
    }
}
