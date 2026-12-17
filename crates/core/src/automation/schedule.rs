use std::collections::HashSet;

use crate::time_parse::{add_civil_days, civil_from_days, days_from_civil};

use super::AutomationError;
use super::models::{
    AutomationSchedule, AutomationScheduleKind, MAX_SCHEDULE_SEARCH_DAYS, parse_time_of_day,
};

/// Local wall-clock date/time components with weekday `0=Sun..=6=Sat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub weekday: u8,
}

/// Abstraction over the host's local timezone so scheduling math stays unit-testable.
pub trait LocalCalendar: Send + Sync {
    /// Converts UTC epoch milliseconds into local wall-clock date/time components.
    fn utc_ms_to_local(&self, utc_ms: i64) -> LocalDateTime;
    /// Converts local wall-clock date/time into UTC epoch milliseconds.
    ///
    /// `day` may exceed the month's day count; implementations normalize it via
    /// civil-day arithmetic (e.g. day 32 of January becomes February 1).
    fn local_to_utc_ms(
        &self,
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
    ) -> Option<i64>;
}

/// Calendar backed by the host's local timezone (`libc::localtime_r` / `libc::mktime`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemLocalCalendar;

impl LocalCalendar for SystemLocalCalendar {
    fn utc_ms_to_local(&self, utc_ms: i64) -> LocalDateTime {
        let secs = utc_ms.div_euclid(1_000);
        let Some(time) = secs_to_time_t(secs) else {
            return utc_ms_to_local_utc_fallback(utc_ms);
        };
        // SAFETY: `tm_val` is zero-initialized and only read after `localtime_r`
        // succeeds (non-null return). `localtime_r` writes all fields of `tm`.
        let mut tm_val: libc::tm = unsafe { std::mem::zeroed() };
        let result = unsafe { libc::localtime_r(&time, &mut tm_val) };
        if result.is_null() {
            return utc_ms_to_local_utc_fallback(utc_ms);
        }
        LocalDateTime {
            year: tm_val.tm_year.saturating_add(1900),
            month: u8::try_from(tm_val.tm_mon.clamp(0, 11) + 1).unwrap_or(1),
            day: u8::try_from(tm_val.tm_mday.clamp(1, 31)).unwrap_or(1),
            hour: u8::try_from(tm_val.tm_hour.clamp(0, 23)).unwrap_or(0),
            minute: u8::try_from(tm_val.tm_min.clamp(0, 59)).unwrap_or(0),
            second: u8::try_from(tm_val.tm_sec.clamp(0, 60)).unwrap_or(0),
            weekday: u8::try_from(tm_val.tm_wday.clamp(0, 6)).unwrap_or(0),
        }
    }

    fn local_to_utc_ms(
        &self,
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
    ) -> Option<i64> {
        let mut tm_val: libc::tm = unsafe { std::mem::zeroed() };
        tm_val.tm_year = year.checked_sub(1900)?;
        tm_val.tm_mon = i32::from(month).checked_sub(1)?;
        tm_val.tm_mday = i32::from(day);
        tm_val.tm_hour = i32::from(hour);
        tm_val.tm_min = i32::from(minute);
        tm_val.tm_sec = i32::from(second);
        // Let the OS resolve DST for this wall-clock time.
        tm_val.tm_isdst = -1;
        // SAFETY: `tm_val` is fully initialized above; `mktime` only reads and
        // normalizes it in place.
        let secs = unsafe { libc::mktime(&mut tm_val) };
        let secs_i64 = time_t_to_secs(secs)?;
        if secs_i64 == -1 {
            return None;
        }
        secs_i64.checked_mul(1_000)
    }
}

#[cfg(target_pointer_width = "64")]
fn secs_to_time_t(secs: i64) -> Option<libc::time_t> {
    Some(secs)
}

#[cfg(not(target_pointer_width = "64"))]
fn secs_to_time_t(secs: i64) -> Option<libc::time_t> {
    libc::time_t::try_from(secs).ok()
}

#[cfg(target_pointer_width = "64")]
fn time_t_to_secs(secs: libc::time_t) -> Option<i64> {
    Some(secs)
}

#[cfg(not(target_pointer_width = "64"))]
fn time_t_to_secs(secs: libc::time_t) -> Option<i64> {
    i64::try_from(secs).ok()
}

/// Pure-Rust calendar with a fixed UTC offset (no OS or `TZ` dependency).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedOffsetCalendar {
    pub offset_secs: i32,
}

impl FixedOffsetCalendar {
    pub const fn new(offset_secs: i32) -> Self {
        Self { offset_secs }
    }
}

impl LocalCalendar for FixedOffsetCalendar {
    fn utc_ms_to_local(&self, utc_ms: i64) -> LocalDateTime {
        let local_ms = utc_ms.saturating_add(i64::from(self.offset_secs).saturating_mul(1_000));
        civil_local_from_epoch_ms(local_ms)
    }

    fn local_to_utc_ms(
        &self,
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
    ) -> Option<i64> {
        let days = days_from_civil(i64::from(year), u32::from(month), u32::from(day));
        let secs = days
            .checked_mul(86_400)?
            .checked_add(i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second))?
            .checked_sub(i64::from(self.offset_secs))?;
        secs.checked_mul(1_000)
    }
}

/// Computes the next occurrence strictly after `after_ms` for any schedule kind.
///
/// Returns `Ok(None)` only for exhausted `once` schedules. All other kinds return
/// an `InvalidInput { code: "schedule_no_future_occurrence" }` error when no
/// occurrence exists within [`MAX_SCHEDULE_SEARCH_DAYS`] days.
pub fn next_occurrence(
    sc: &AutomationSchedule,
    after_ms: i64,
    calendar: &dyn LocalCalendar,
) -> Result<Option<i64>, AutomationError> {
    match sc.kind {
        AutomationScheduleKind::Once => Ok(sc
            .run_ats_ms
            .iter()
            .copied()
            .filter(|ts| *ts > after_ms)
            .min()),
        AutomationScheduleKind::Daily
        | AutomationScheduleKind::Weekly
        | AutomationScheduleKind::Monthly => find_calendar_occurrence(sc, after_ms, calendar),
        AutomationScheduleKind::Interval => find_interval_occurrence(sc, after_ms, calendar),
    }
}

fn find_calendar_occurrence(
    sc: &AutomationSchedule,
    after_ms: i64,
    calendar: &dyn LocalCalendar,
) -> Result<Option<i64>, AutomationError> {
    let slots = sorted_time_slots(sc)?;
    let skip_dates = parse_skip_dates(&sc.skip_dates);
    let start = calendar.utc_ms_to_local(after_ms);
    for offset in 0..=MAX_SCHEDULE_SEARCH_DAYS as i64 {
        let (year, month, day) = add_civil_days(start.year, start.month, start.day, offset);
        let weekday = weekday_of(year, month, day);
        if is_day_excluded(sc, &skip_dates, year, month, day, weekday) {
            continue;
        }
        match sc.kind {
            AutomationScheduleKind::Weekly if !sc.weekdays.contains(&weekday) => continue,
            AutomationScheduleKind::Monthly if !sc.days_of_month.contains(&day) => continue,
            _ => {}
        }
        for &(hour, minute) in &slots {
            let Some(candidate_ms) = calendar.local_to_utc_ms(year, month, day, hour, minute, 0)
            else {
                continue;
            };
            if candidate_ms > after_ms {
                return Ok(Some(candidate_ms));
            }
        }
    }
    Err(no_future_occurrence_error(sc.kind))
}

fn find_interval_occurrence(
    sc: &AutomationSchedule,
    after_ms: i64,
    calendar: &dyn LocalCalendar,
) -> Result<Option<i64>, AutomationError> {
    let interval_minutes = i64::from(sc.interval_minutes);
    if interval_minutes <= 0 {
        return Err(invalid_input(
            "invalid_schedule",
            "intervalMinutes must be positive",
        ));
    }
    let interval_ms = interval_minutes.saturating_mul(60_000);
    let truncated_ms = after_ms.div_euclid(1_000).saturating_mul(1_000);
    let mut candidate_ms = truncated_ms.saturating_add(interval_ms);
    if candidate_ms <= after_ms {
        candidate_ms = candidate_ms.saturating_add(1_000);
    }
    let skip_dates = parse_skip_dates(&sc.skip_dates);
    let candidate_local = calendar.utc_ms_to_local(candidate_ms);
    let candidate_weekday = weekday_of(
        candidate_local.year,
        candidate_local.month,
        candidate_local.day,
    );
    if !is_day_excluded(
        sc,
        &skip_dates,
        candidate_local.year,
        candidate_local.month,
        candidate_local.day,
        candidate_weekday,
    ) {
        return Ok(Some(candidate_ms));
    }

    let start = calendar.utc_ms_to_local(after_ms);
    for offset in 1..=MAX_SCHEDULE_SEARCH_DAYS as i64 {
        let (year, month, day) = add_civil_days(start.year, start.month, start.day, offset);
        let weekday = weekday_of(year, month, day);
        if is_day_excluded(sc, &skip_dates, year, month, day, weekday) {
            continue;
        }
        let Some(midnight_ms) = calendar.local_to_utc_ms(year, month, day, 0, 0, 0) else {
            continue;
        };
        if midnight_ms > after_ms {
            return Ok(Some(midnight_ms));
        }
    }
    Err(no_future_occurrence_error(sc.kind))
}

fn sorted_time_slots(sc: &AutomationSchedule) -> Result<Vec<(u8, u8)>, AutomationError> {
    let mut slots = Vec::with_capacity(sc.times_of_day.len().max(1));
    if !sc.times_of_day.is_empty() {
        for raw in &sc.times_of_day {
            slots.push(parse_time_of_day(raw)?);
        }
    } else if !sc.time_of_day.trim().is_empty() {
        slots.push(parse_time_of_day(&sc.time_of_day)?);
    }
    if slots.is_empty() {
        return Err(invalid_input(
            "invalid_schedule",
            "timeOfDay must be in HH:MM format",
        ));
    }
    slots.sort_unstable();
    slots.dedup();
    Ok(slots)
}

fn parse_skip_dates(raw: &[String]) -> HashSet<(i32, u8, u8)> {
    let mut out = HashSet::with_capacity(raw.len());
    for entry in raw {
        if let Some(key) = parse_date_key(entry) {
            out.insert(key);
        }
    }
    out
}

fn parse_date_key(raw: &str) -> Option<(i32, u8, u8)> {
    let mut parts = raw.trim().split('-');
    let year = parts.next()?.parse::<i32>().ok()?;
    let month = parts.next()?.parse::<u8>().ok()?;
    let day = parts.next()?.parse::<u8>().ok()?;
    if parts.next().is_some()
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(1..=9999).contains(&year)
    {
        return None;
    }
    Some((year, month, day))
}

fn is_day_excluded(
    sc: &AutomationSchedule,
    skip_dates: &HashSet<(i32, u8, u8)>,
    year: i32,
    month: u8,
    day: u8,
    weekday: u8,
) -> bool {
    sc.skip_weekdays.contains(&weekday) || skip_dates.contains(&(year, month, day))
}

fn weekday_of(year: i32, month: u8, day: u8) -> u8 {
    let days = days_from_civil(i64::from(year), u32::from(month), u32::from(day));
    u8::try_from(days.saturating_add(4).rem_euclid(7)).unwrap_or(0)
}

fn civil_local_from_epoch_ms(local_ms: i64) -> LocalDateTime {
    let secs = local_ms.div_euclid(1_000);
    let days = secs.div_euclid(86_400);
    let sec_of_day = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    LocalDateTime {
        year,
        month,
        day,
        hour: u8::try_from(sec_of_day / 3_600).unwrap_or(0),
        minute: u8::try_from((sec_of_day % 3_600) / 60).unwrap_or(0),
        second: u8::try_from(sec_of_day % 60).unwrap_or(0),
        weekday: u8::try_from(days.saturating_add(4).rem_euclid(7)).unwrap_or(0),
    }
}

/// UTC fallback used when `libc::localtime_r` cannot convert a timestamp.
fn utc_ms_to_local_utc_fallback(utc_ms: i64) -> LocalDateTime {
    civil_local_from_epoch_ms(utc_ms)
}

fn invalid_input(code: &'static str, message: impl Into<String>) -> AutomationError {
    AutomationError::InvalidInput {
        code,
        message: message.into(),
    }
}

fn no_future_occurrence_error(kind: AutomationScheduleKind) -> AutomationError {
    invalid_input(
        "schedule_no_future_occurrence",
        format!(
            "no future occurrence found within {MAX_SCHEDULE_SEARCH_DAYS} days for {} schedule",
            kind.as_str()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::AutomationError;
    use crate::time_parse::{add_civil_days, days_from_civil};

    /// Builds the UTC epoch milliseconds for a wall-clock time in a fixed-offset zone.
    fn local_utc_ms(offset_secs: i32, y: i32, m: u8, d: u8, h: u8, min: u8, s: u8) -> i64 {
        let days = days_from_civil(i64::from(y), u32::from(m), u32::from(d));
        days * 86_400_000
            + i64::from(h) * 3_600_000
            + i64::from(min) * 60_000
            + i64::from(s) * 1_000
            - i64::from(offset_secs) * 1_000
    }

    #[test]
    fn next_occurrence_once_picks_next_future_timestamp_or_none() {
        let offset = 7 * 3600;
        let cal = FixedOffsetCalendar::new(offset);
        let past = local_utc_ms(offset, 2026, 12, 20, 9, 0, 0);
        let equal = local_utc_ms(offset, 2026, 12, 21, 9, 0, 0);
        let future = local_utc_ms(offset, 2026, 12, 22, 9, 0, 0);
        let sc = AutomationSchedule {
            kind: AutomationScheduleKind::Once,
            run_at_ms: Some(past),
            run_ats_ms: vec![past, equal, future],
            ..Default::default()
        };

        assert_eq!(
            next_occurrence(&sc, equal, &cal).expect("once next"),
            Some(future),
            "a runAt equal to after_ms is not in the future; pick the next one"
        );
        assert_eq!(
            next_occurrence(&sc, past - 1, &cal).expect("once future"),
            Some(past)
        );
        assert_eq!(
            next_occurrence(&sc, future, &cal).expect("once exhausted"),
            None
        );
        assert_eq!(
            next_occurrence(&sc, future + 123_456, &cal).expect("once elapsed"),
            None
        );
    }

    #[test]
    fn next_occurrence_daily_handles_multi_times_skip_weekdays_and_skip_dates() {
        let offset = 7 * 3600;
        let cal = FixedOffsetCalendar::new(offset);
        let sc = AutomationSchedule {
            kind: AutomationScheduleKind::Daily,
            time_of_day: "08:00".to_string(),
            times_of_day: vec!["08:00".to_string(), "17:30".to_string()],
            skip_weekdays: vec![0, 6],
            skip_dates: vec!["2026-12-21".to_string()],
            ..Default::default()
        };

        let monday_10 = local_utc_ms(offset, 2026, 12, 21, 10, 0, 0);
        assert_eq!(
            cal.utc_ms_to_local(monday_10).weekday,
            1,
            "2026-12-21 must be Monday"
        );
        // Monday is a skipDate and the later slot already passed -> Tuesday 08:00 local.
        assert_eq!(
            next_occurrence(&sc, monday_10, &cal).expect("daily next"),
            Some(local_utc_ms(offset, 2026, 12, 22, 8, 0, 0))
        );

        // Same day before a later slot picks the later slot.
        let tuesday_09 = local_utc_ms(offset, 2026, 12, 22, 9, 0, 0);
        assert_eq!(
            next_occurrence(&sc, tuesday_09, &cal).expect("daily later slot"),
            Some(local_utc_ms(offset, 2026, 12, 22, 17, 30, 0))
        );

        // Friday after the last slot skips the weekend and the Monday holiday -> Tuesday.
        let friday_18 = local_utc_ms(offset, 2026, 12, 18, 18, 0, 0);
        assert_eq!(
            next_occurrence(&sc, friday_18, &cal).expect("daily across weekend"),
            Some(local_utc_ms(offset, 2026, 12, 22, 8, 0, 0))
        );
    }

    #[test]
    fn next_occurrence_weekly_respects_weekdays_and_skip_dates() {
        let offset = -5 * 3600;
        let cal = FixedOffsetCalendar::new(offset);
        let sc = AutomationSchedule {
            kind: AutomationScheduleKind::Weekly,
            time_of_day: "09:00".to_string(),
            times_of_day: vec!["09:00".to_string()],
            weekdays: vec![3],
            skip_dates: vec!["2026-12-23".to_string()],
            ..Default::default()
        };

        let monday_noon = local_utc_ms(offset, 2026, 12, 21, 12, 0, 0);
        assert_eq!(cal.utc_ms_to_local(monday_noon).weekday, 1);
        // First Wednesday (Dec 23) is excluded by skipDates -> next Wednesday Dec 30.
        assert_eq!(
            next_occurrence(&sc, monday_noon, &cal).expect("weekly skip date"),
            Some(local_utc_ms(offset, 2026, 12, 30, 9, 0, 0))
        );

        let no_skip = AutomationSchedule {
            skip_dates: Vec::new(),
            ..sc.clone()
        };
        let wednesday_exact = local_utc_ms(offset, 2026, 12, 23, 9, 0, 0);
        assert_eq!(
            next_occurrence(&no_skip, wednesday_exact, &cal).expect("weekly strict after"),
            Some(local_utc_ms(offset, 2026, 12, 30, 9, 0, 0))
        );
        assert_eq!(
            next_occurrence(&no_skip, wednesday_exact - 1, &cal).expect("weekly exact include"),
            Some(wednesday_exact)
        );
    }

    #[test]
    fn next_occurrence_monthly_skips_short_months_and_respects_leap_year() {
        let offset = 7 * 3600;
        let cal = FixedOffsetCalendar::new(offset);
        let day31 = AutomationSchedule {
            kind: AutomationScheduleKind::Monthly,
            time_of_day: "09:00".to_string(),
            times_of_day: vec!["09:00".to_string()],
            days_of_month: vec![31],
            ..Default::default()
        };

        let jan31_10 = local_utc_ms(offset, 2026, 1, 31, 10, 0, 0);
        assert_eq!(
            next_occurrence(&day31, jan31_10, &cal).expect("monthly 31"),
            Some(local_utc_ms(offset, 2026, 3, 31, 9, 0, 0)),
            "day 31 skips February and lands on March 31"
        );

        let mar31_10 = local_utc_ms(offset, 2026, 3, 31, 10, 0, 0);
        assert_eq!(
            next_occurrence(&day31, mar31_10, &cal).expect("monthly 31 across April"),
            Some(local_utc_ms(offset, 2026, 5, 31, 9, 0, 0)),
            "day 31 skips April and lands on May 31"
        );

        let day29 = AutomationSchedule {
            kind: AutomationScheduleKind::Monthly,
            time_of_day: "09:00".to_string(),
            times_of_day: vec!["09:00".to_string()],
            days_of_month: vec![29],
            ..Default::default()
        };
        let feb1_2024 = local_utc_ms(offset, 2024, 2, 1, 0, 0, 0);
        assert_eq!(
            next_occurrence(&day29, feb1_2024, &cal).expect("monthly leap year"),
            Some(local_utc_ms(offset, 2024, 2, 29, 9, 0, 0)),
            "Feb 2024 has Feb 29"
        );
        let feb1_2026 = local_utc_ms(offset, 2026, 2, 1, 0, 0, 0);
        assert_eq!(
            next_occurrence(&day29, feb1_2026, &cal).expect("monthly non-leap year"),
            Some(local_utc_ms(offset, 2026, 3, 29, 9, 0, 0)),
            "Feb 2026 has no Feb 29 -> March 29"
        );
    }

    #[test]
    fn next_occurrence_interval_truncates_subseconds_and_jumps_skipped_days() {
        let offset = 7 * 3600;
        let cal = FixedOffsetCalendar::new(offset);
        let sc = AutomationSchedule {
            kind: AutomationScheduleKind::Interval,
            interval_minutes: 60,
            skip_weekdays: vec![3],
            skip_dates: vec!["2026-12-24".to_string()],
            ..Default::default()
        };

        // 10:00:00.999 local -> truncate to 10:00:00 + 60m = 11:00:00 (strictly future).
        let after = local_utc_ms(offset, 2026, 12, 22, 10, 0, 0) + 999;
        let next = next_occurrence(&sc, after, &cal)
            .expect("interval next")
            .expect("interval must yield a timestamp");
        assert_eq!(next, local_utc_ms(offset, 2026, 12, 22, 11, 0, 0));
        assert!(next > after);
        assert_eq!(next.rem_euclid(1_000), 0);

        // Tuesday 23:30 + 60m = Wednesday 00:30 (skipped weekday); Thursday is a
        // skipDate -> first allowed day at 00:00 local is Friday Dec 25.
        let late_tuesday = local_utc_ms(offset, 2026, 12, 22, 23, 30, 0);
        assert_eq!(cal.utc_ms_to_local(late_tuesday).weekday, 2);
        assert_eq!(
            next_occurrence(&sc, late_tuesday, &cal).expect("interval jump weekday"),
            Some(local_utc_ms(offset, 2026, 12, 25, 0, 0, 0))
        );

        // Candidate day is excluded by skipDates only.
        let date_only_skip = AutomationSchedule {
            kind: AutomationScheduleKind::Interval,
            interval_minutes: 30,
            skip_dates: vec!["2026-12-23".to_string()],
            ..Default::default()
        };
        let tuesday_2330_sub = local_utc_ms(offset, 2026, 12, 22, 23, 30, 0) + 500;
        assert_eq!(
            next_occurrence(&date_only_skip, tuesday_2330_sub, &cal).expect("interval jump date"),
            Some(local_utc_ms(offset, 2026, 12, 24, 0, 0, 0))
        );
    }

    #[test]
    fn next_occurrence_errors_when_no_occurrence_within_731_days() {
        let offset = 7 * 3600;
        let cal = FixedOffsetCalendar::new(offset);
        let start = local_utc_ms(offset, 2026, 1, 31, 10, 0, 0);
        let start_local = cal.utc_ms_to_local(start);
        let mut skip_dates = Vec::new();
        for offset_days in 0..=(MAX_SCHEDULE_SEARCH_DAYS as i64) {
            let (y, m, d) = add_civil_days(
                start_local.year,
                start_local.month,
                start_local.day,
                offset_days,
            );
            if d == 31 {
                skip_dates.push(format!("{y:04}-{m:02}-{d:02}"));
            }
        }
        assert!(
            skip_dates.len() >= 12,
            "expected 2+ years of 31st dates, got {}",
            skip_dates.len()
        );
        let sc = AutomationSchedule {
            kind: AutomationScheduleKind::Monthly,
            time_of_day: "09:00".to_string(),
            times_of_day: vec!["09:00".to_string()],
            days_of_month: vec![31],
            skip_dates,
            ..Default::default()
        };

        let err = next_occurrence(&sc, start, &cal).expect_err("must exhaust 731-day window");
        assert!(
            matches!(
                err,
                AutomationError::InvalidInput {
                    code: "schedule_no_future_occurrence",
                    ..
                }
            ),
            "expected schedule_no_future_occurrence, got {err:?}"
        );
    }

    #[test]
    fn fixed_offset_calendar_handles_epoch_weekdays_and_negative_offsets() {
        let utc = FixedOffsetCalendar::new(0);
        let dt = utc.utc_ms_to_local(0);
        assert_eq!((dt.year, dt.month, dt.day), (1970, 1, 1));
        assert_eq!((dt.hour, dt.minute, dt.second), (0, 0, 0));
        assert_eq!(dt.weekday, 4, "1970-01-01 was Thursday");

        let est = FixedOffsetCalendar::new(-5 * 3600);
        let dt = est.utc_ms_to_local(0);
        assert_eq!((dt.year, dt.month, dt.day, dt.hour), (1969, 12, 31, 19));
        assert_eq!(dt.weekday, 3, "1969-12-31 was Wednesday");
        assert_eq!(est.local_to_utc_ms(1969, 12, 31, 19, 0, 0), Some(0));

        let plus7 = FixedOffsetCalendar::new(7 * 3600);
        let expected = local_utc_ms(7 * 3600, 2026, 12, 22, 8, 0, 0);
        assert_eq!(plus7.local_to_utc_ms(2026, 12, 22, 8, 0, 0), Some(expected));
    }

    #[test]
    fn system_local_calendar_round_trips_reasonable_timestamp() {
        let cal = SystemLocalCalendar;
        let ts = local_utc_ms(0, 2026, 12, 9, 11, 30, 0);
        let local = cal.utc_ms_to_local(ts);
        assert!(
            (0..=6).contains(&local.weekday),
            "weekday out of range: {}",
            local.weekday
        );
        assert!((1..=12).contains(&local.month));
        assert!((1..=31).contains(&local.day));
        let back = cal
            .local_to_utc_ms(
                local.year,
                local.month,
                local.day,
                local.hour,
                local.minute,
                local.second,
            )
            .expect("local_to_utc_ms round trip");
        assert!(
            (back - ts).abs() <= 1_000,
            "system calendar round trip drifted: {back} vs {ts}"
        );
    }
}
