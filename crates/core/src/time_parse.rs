/// Parses an RFC3339 timestamp string into UTC epoch milliseconds.
///
/// Rejects Go zero-time values (`year <= 1`) and invalid calendar dates or timezone offsets.
pub fn parse_rfc3339_to_millis(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if !s.is_ascii() || s.len() < 20 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }

    let year = parse_digits(&bytes[0..4])?;
    if year <= 1 {
        return None;
    }
    let month = u32::try_from(parse_digits(&bytes[5..7])?).ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let day = u32::try_from(parse_digits(&bytes[8..10])?).ok()?;
    if day < 1 || day > days_in_month(year, month) {
        return None;
    }

    let hour = parse_digits(&bytes[11..13])?;
    let minute = parse_digits(&bytes[14..16])?;
    let second = parse_digits(&bytes[17..19])?;
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..60).contains(&second) {
        return None;
    }

    let mut rest = &bytes[19..];
    let mut millis = 0_i64;
    if rest.first() == Some(&b'.') {
        rest = &rest[1..];
        let frac_len = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if frac_len == 0 {
            return None;
        }
        let d0 = i64::from(rest[0] - b'0');
        let d1 = if frac_len > 1 {
            i64::from(rest[1] - b'0')
        } else {
            0
        };
        let d2 = if frac_len > 2 {
            i64::from(rest[2] - b'0')
        } else {
            0
        };
        millis = d0 * 100 + d1 * 10 + d2;
        rest = &rest[frac_len..];
    }

    let offset_secs = match rest {
        [b'Z' | b'z'] => 0_i64,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let tz_h = parse_digits(&[*h1, *h2])?;
            let tz_m = parse_digits(&[*m1, *m2])?;
            if !(0..24).contains(&tz_h) || !(0..60).contains(&tz_m) {
                return None;
            }
            let abs_secs = tz_h * 3600 + tz_m * 60;
            if *sign == b'+' { abs_secs } else { -abs_secs }
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let utc_secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second)?
        .checked_sub(offset_secs)?;
    utc_secs.checked_mul(1000)?.checked_add(millis)
}

/// Parses either Unix epoch seconds (`>= 1e9`), Unix epoch milliseconds (`>= 1e12`),
/// or an RFC3339 timestamp string into UTC epoch milliseconds.
pub fn parse_flexible_timestamp_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        return epoch_int_to_millis(n);
    }
    if let Ok(v) = trimmed.parse::<f64>() {
        return epoch_float_to_millis(v);
    }
    parse_rfc3339_to_millis(trimmed)
}

pub(crate) fn epoch_int_to_millis(n: i64) -> Option<i64> {
    if n >= 1_000_000_000_000 {
        Some(n)
    } else if n >= 1_000_000_000 {
        n.checked_mul(1000)
    } else {
        None
    }
}

pub(crate) fn epoch_float_to_millis(v: f64) -> Option<i64> {
    if !v.is_finite() {
        return None;
    }
    if (1e12..=9e18).contains(&v) {
        Some(v.round() as i64)
    } else if (1e9..1e12).contains(&v) {
        Some((v * 1000.0).round() as i64)
    } else {
        None
    }
}

fn parse_digits(bytes: &[u8]) -> Option<i64> {
    let mut acc = 0_i64;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc * 10 + i64::from(b - b'0');
    }
    Some(acc)
}

fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

pub(crate) fn days_in_month(year: i64, month: u32) -> u32 {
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
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days algorithm relative to 1970-01-01.
pub(crate) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's days-to-civil inverse algorithm relative to 1970-01-01.
pub(crate) fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z.saturating_add(719_468);
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year as i32, m as u8, d as u8)
}

/// Adds `offset_days` civil days to `(year, month, day)` and returns the resulting date.
pub(crate) fn add_civil_days(year: i32, month: u8, day: u8, offset_days: i64) -> (i32, u8, u8) {
    let days = days_from_civil(i64::from(year), u32::from(month), u32::from(day))
        .saturating_add(offset_days);
    civil_from_days(days)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc3339_utc_fractional_and_offsets() {
        assert_eq!(parse_rfc3339_to_millis("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_to_millis("2026-12-09T11:30:00.500Z"),
            Some(1_796_815_800_500)
        );
        assert_eq!(
            parse_rfc3339_to_millis("2026-12-09T18:30:00+07:00"),
            Some(1_796_815_800_000)
        );
        assert_eq!(
            parse_rfc3339_to_millis("2024-02-29T00:00:00Z"),
            Some(1_709_164_800_000)
        );
        assert_eq!(parse_rfc3339_to_millis("0001-01-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_to_millis("not-a-date"), None);
    }

    #[test]
    fn parses_rfc3339_edge_cases_and_invalid_inputs() {
        assert_eq!(
            parse_rfc3339_to_millis("2026-12-09T11:30:00.5Z"),
            Some(1_796_815_800_500)
        );
        assert_eq!(
            parse_rfc3339_to_millis("2026-12-09T11:30:00.05Z"),
            Some(1_796_815_800_050)
        );
        assert_eq!(
            parse_rfc3339_to_millis("2026-12-09T11:30:00.123999Z"),
            Some(1_796_815_800_123)
        );
        assert_eq!(
            parse_rfc3339_to_millis("2026-12-09T06:30:00-05:00"),
            Some(1_796_815_800_000)
        );
        assert_eq!(
            parse_rfc3339_to_millis("1969-12-31T23:59:59.900Z"),
            Some(-100)
        );
        assert!(parse_rfc3339_to_millis("2000-02-29T00:00:00Z").is_some());
        assert_eq!(parse_rfc3339_to_millis("1900-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_to_millis("2026-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_to_millis("2026-04-31T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_to_millis("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_to_millis("2026-12-09T24:00:00Z"), None);
        assert_eq!(parse_rfc3339_to_millis("2026-12-09T11:30:00.Z"), None);
        assert_eq!(parse_rfc3339_to_millis("2026-12-09T11:30:00"), None);
        assert_eq!(parse_rfc3339_to_millis("2026-12-09T11:30:00+25:00"), None);
        assert_eq!(parse_rfc3339_to_millis("0000-01-01T00:00:00Z"), None);
    }

    #[test]
    fn parses_flexible_epoch_seconds_millis_and_iso() {
        assert_eq!(
            parse_flexible_timestamp_ms("1796815800"),
            Some(1_796_815_800_000)
        );
        assert_eq!(
            parse_flexible_timestamp_ms("1796815800123"),
            Some(1_796_815_800_123)
        );
        assert_eq!(
            parse_flexible_timestamp_ms("2026-12-09T11:30:00Z"),
            Some(1_796_815_800_000)
        );
        assert_eq!(parse_flexible_timestamp_ms("0"), None);
        assert_eq!(parse_flexible_timestamp_ms(""), None);
    }

    #[test]
    fn civil_day_helpers_round_trip_leap_years_and_epoch_origin() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(add_civil_days(2024, 2, 28, 1), (2024, 2, 29));
        assert_eq!(add_civil_days(2026, 2, 28, 1), (2026, 3, 1));
        assert_eq!(add_civil_days(2024, 2, 29, 1), (2024, 3, 1));
        assert_eq!(add_civil_days(2026, 12, 31, 1), (2027, 1, 1));
        assert_eq!(add_civil_days(2024, 1, 1, -1), (2023, 12, 31));

        for (year, month, day) in [
            (1969, 12, 31),
            (1970, 1, 1),
            (2000, 2, 29),
            (2024, 2, 29),
            (2026, 12, 17),
            (2100, 3, 1),
        ] {
            let days = days_from_civil(i64::from(year), u32::from(month), u32::from(day));
            assert_eq!(civil_from_days(days), (year, month, day));
        }
    }

    #[test]
    fn parses_flexible_epoch_floats_and_rejects_invalid_numbers() {
        assert_eq!(
            parse_flexible_timestamp_ms("1796815800.5"),
            Some(1_796_815_800_500)
        );
        assert_eq!(
            parse_flexible_timestamp_ms("  2026-12-09T11:30:00Z  "),
            Some(1_796_815_800_000)
        );
        assert_eq!(parse_flexible_timestamp_ms("999999999"), None);
        assert_eq!(parse_flexible_timestamp_ms("-1796815800"), None);
        assert_eq!(parse_flexible_timestamp_ms("NaN"), None);
        assert_eq!(parse_flexible_timestamp_ms("inf"), None);
    }
}
