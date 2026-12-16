//! Go `time` layout parser/formatter and Go `time.Duration` parser/formatter backed by `chrono`.

use std::fmt::Write as _;

use chrono::{
    DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Utc,
};
use rscue_core::value::{BottomKind, ValidatorError};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Literal(String),
    Year4,
    Year2,
    MonthFull,
    MonthAbbr,
    Month2,
    Month1,
    WeekdayFull,
    WeekdayAbbr,
    Day2,
    DaySpace,
    Day1,
    Hour24,
    Hour12Zero,
    Hour12,
    Minute2,
    Minute1,
    Second2,
    Second1,
    FracZero {
        sep: char,
        digits: usize,
    },
    FracNine {
        sep: char,
        digits: usize,
    },
    AmPmUpper,
    AmPmLower,
    ZoneOffset {
        iso_z: bool,
        colon: bool,
        seconds: bool,
        short: bool,
    },
    ZoneAbbr,
}

#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn tokenize_layout(layout: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut i = 0;
    let bytes = layout.as_bytes();
    let mut lit = String::new();

    let flush_lit = |lit: &mut String, tokens: &mut Vec<Token>| {
        if !lit.is_empty() {
            tokens.push(Token::Literal(std::mem::take(lit)));
        }
    };

    while i < bytes.len() {
        let rest = &layout[i..];
        let matched: Option<(Token, usize)> = if rest.starts_with("January") {
            Some((Token::MonthFull, 7))
        } else if rest.starts_with("Jan") {
            Some((Token::MonthAbbr, 3))
        } else if rest.starts_with("Monday") {
            Some((Token::WeekdayFull, 6))
        } else if rest.starts_with("Mon") {
            Some((Token::WeekdayAbbr, 3))
        } else if rest.starts_with("2006") {
            Some((Token::Year4, 4))
        } else if rest.starts_with("06") {
            Some((Token::Year2, 2))
        } else if rest.starts_with("01") {
            Some((Token::Month2, 2))
        } else if rest.starts_with("02") {
            Some((Token::Day2, 2))
        } else if rest.starts_with("_2") {
            Some((Token::DaySpace, 2))
        } else if rest.starts_with("15") {
            Some((Token::Hour24, 2))
        } else if rest.starts_with("03") {
            Some((Token::Hour12Zero, 2))
        } else if rest.starts_with("04") {
            Some((Token::Minute2, 2))
        } else if rest.starts_with("05") {
            Some((Token::Second2, 2))
        } else if rest.starts_with("PM") {
            Some((Token::AmPmUpper, 2))
        } else if rest.starts_with("pm") {
            Some((Token::AmPmLower, 2))
        } else if rest.starts_with("MST") {
            Some((Token::ZoneAbbr, 3))
        } else if rest.starts_with("Z07:00:00") {
            Some((
                Token::ZoneOffset {
                    iso_z: true,
                    colon: true,
                    seconds: true,
                    short: false,
                },
                9,
            ))
        } else if rest.starts_with("Z070000") {
            Some((
                Token::ZoneOffset {
                    iso_z: true,
                    colon: false,
                    seconds: true,
                    short: false,
                },
                7,
            ))
        } else if rest.starts_with("Z07:00") {
            Some((
                Token::ZoneOffset {
                    iso_z: true,
                    colon: true,
                    seconds: false,
                    short: false,
                },
                6,
            ))
        } else if rest.starts_with("Z0700") {
            Some((
                Token::ZoneOffset {
                    iso_z: true,
                    colon: false,
                    seconds: false,
                    short: false,
                },
                5,
            ))
        } else if rest.starts_with("Z07") {
            Some((
                Token::ZoneOffset {
                    iso_z: true,
                    colon: false,
                    seconds: false,
                    short: true,
                },
                3,
            ))
        } else if rest.starts_with("-07:00:00") {
            Some((
                Token::ZoneOffset {
                    iso_z: false,
                    colon: true,
                    seconds: true,
                    short: false,
                },
                9,
            ))
        } else if rest.starts_with("-070000") {
            Some((
                Token::ZoneOffset {
                    iso_z: false,
                    colon: false,
                    seconds: true,
                    short: false,
                },
                7,
            ))
        } else if rest.starts_with("-07:00") {
            Some((
                Token::ZoneOffset {
                    iso_z: false,
                    colon: true,
                    seconds: false,
                    short: false,
                },
                6,
            ))
        } else if rest.starts_with("-0700") {
            Some((
                Token::ZoneOffset {
                    iso_z: false,
                    colon: false,
                    seconds: false,
                    short: false,
                },
                5,
            ))
        } else if rest.starts_with("-07") {
            Some((
                Token::ZoneOffset {
                    iso_z: false,
                    colon: false,
                    seconds: false,
                    short: true,
                },
                3,
            ))
        } else if (rest.starts_with('.') || rest.starts_with(',')) && rest[1..].starts_with('0') {
            let sep = rest.chars().next().expect("non-empty");
            let count = rest[1..].bytes().take_while(|&b| b == b'0').count();
            Some((Token::FracZero { sep, digits: count }, 1 + count))
        } else if (rest.starts_with('.') || rest.starts_with(',')) && rest[1..].starts_with('9') {
            let sep = rest.chars().next().expect("non-empty");
            let count = rest[1..].bytes().take_while(|&b| b == b'9').count();
            Some((Token::FracNine { sep, digits: count }, 1 + count))
        } else if rest.starts_with('1') && !is_ascii_digit_at(bytes, i + 1) {
            Some((Token::Month1, 1))
        } else if rest.starts_with('2') && !is_ascii_digit_at(bytes, i + 1) {
            Some((Token::Day1, 1))
        } else if rest.starts_with('3') && !is_ascii_digit_at(bytes, i + 1) {
            Some((Token::Hour12, 1))
        } else if rest.starts_with('4') && !is_ascii_digit_at(bytes, i + 1) {
            Some((Token::Minute1, 1))
        } else if rest.starts_with('5') && !is_ascii_digit_at(bytes, i + 1) {
            Some((Token::Second1, 1))
        } else {
            None
        };

        if let Some((tok, len)) = matched {
            flush_lit(&mut lit, &mut tokens);
            tokens.push(tok);
            i += len;
        } else {
            let ch = rest.chars().next().expect("valid utf8");
            lit.push(ch);
            i += ch.len_utf8();
        }
    }
    flush_lit(&mut lit, &mut tokens);
    tokens
}

#[inline]
fn is_ascii_digit_at(bytes: &[u8], idx: usize) -> bool {
    bytes.get(idx).is_some_and(u8::is_ascii_digit)
}

/// Parses `value` according to Go `layout` and returns a UTC `DateTime<Utc>`.
///
/// # Errors
///
/// Returns an error if parse go time fails.
pub fn parse_go_time(layout: &str, value: &str) -> Result<DateTime<Utc>, ValidatorError> {
    let tokens = tokenize_layout(layout);
    let mut pos = 0usize;
    let bytes = value.as_bytes();

    let mut year: Option<i32> = None;
    let mut month: Option<u32> = None;
    let mut day: Option<u32> = None;
    let mut hour: Option<u32> = None;
    let mut hour12_flag = false;
    let mut is_pm: Option<bool> = None;
    let mut minute: Option<u32> = None;
    let mut second: Option<u32> = None;
    let mut nano: u32 = 0;
    let mut offset_secs: Option<i32> = None;

    let err = || ValidatorError::new(BottomKind::EvalError, format!("invalid time {value:?}"));

    for (tok_idx, tok) in tokens.iter().enumerate() {
        match tok {
            Token::Literal(lit) => {
                if !value[pos..].starts_with(lit.as_str()) {
                    return Err(err());
                }
                pos += lit.len();
            }
            Token::Year4 => {
                let n = read_exact_digits(value, &mut pos, 4).ok_or_else(err)?;
                year = Some(i32::try_from(n).unwrap_or(i32::MAX));
            }
            Token::Year2 => {
                let n = i32::try_from(read_exact_digits(value, &mut pos, 2).ok_or_else(err)?)
                    .unwrap_or(i32::MAX);
                year = Some(if n >= 69 { 1900 + n } else { 2000 + n });
            }
            Token::MonthFull => {
                let (m, consumed) = match_month_name(&value[pos..], Full::Yes).ok_or_else(err)?;
                month = Some(m);
                pos += consumed;
            }
            Token::MonthAbbr => {
                let (m, consumed) = match_month_name(&value[pos..], Full::No).ok_or_else(err)?;
                month = Some(m);
                pos += consumed;
            }
            Token::Month2 => {
                let m = read_exact_digits(value, &mut pos, 2).ok_or_else(err)?;
                if !(1..=12).contains(&m) {
                    return Err(err());
                }
                month = Some(m);
            }
            Token::Month1 => {
                let m = read_1_or_2_digits(value, &mut pos).ok_or_else(err)?;
                if !(1..=12).contains(&m) {
                    return Err(err());
                }
                month = Some(m);
            }
            Token::WeekdayFull => {
                let consumed = match_weekday_name(&value[pos..], Full::Yes).ok_or_else(err)?;
                pos += consumed;
            }
            Token::WeekdayAbbr => {
                let consumed = match_weekday_name(&value[pos..], Full::No).ok_or_else(err)?;
                pos += consumed;
            }
            Token::Day2 => {
                let d = read_exact_digits(value, &mut pos, 2).ok_or_else(err)?;
                if !(1..=31).contains(&d) {
                    return Err(err());
                }
                day = Some(d);
            }
            Token::DaySpace => {
                if pos < bytes.len() && bytes[pos] == b' ' {
                    pos += 1;
                    let d = read_exact_digits(value, &mut pos, 1).ok_or_else(err)?;
                    if !(1..=9).contains(&d) {
                        return Err(err());
                    }
                    day = Some(d);
                } else {
                    let d = read_exact_digits(value, &mut pos, 2).ok_or_else(err)?;
                    if !(1..=31).contains(&d) {
                        return Err(err());
                    }
                    day = Some(d);
                }
            }
            Token::Day1 => {
                let d = read_1_or_2_digits(value, &mut pos).ok_or_else(err)?;
                if !(1..=31).contains(&d) {
                    return Err(err());
                }
                day = Some(d);
            }
            Token::Hour24 => {
                let h = read_exact_digits(value, &mut pos, 2).ok_or_else(err)?;
                if h > 23 {
                    return Err(err());
                }
                hour = Some(h);
            }
            Token::Hour12Zero => {
                let h = read_exact_digits(value, &mut pos, 2).ok_or_else(err)?;
                if !(1..=12).contains(&h) {
                    return Err(err());
                }
                hour = Some(h);
                hour12_flag = true;
            }
            Token::Hour12 => {
                let h = read_1_or_2_digits(value, &mut pos).ok_or_else(err)?;
                if !(1..=12).contains(&h) {
                    return Err(err());
                }
                hour = Some(h);
                hour12_flag = true;
            }
            Token::Minute2 => {
                let m = read_exact_digits(value, &mut pos, 2).ok_or_else(err)?;
                if m > 59 {
                    return Err(err());
                }
                minute = Some(m);
            }
            Token::Minute1 => {
                let m = read_1_or_2_digits(value, &mut pos).ok_or_else(err)?;
                if m > 59 {
                    return Err(err());
                }
                minute = Some(m);
            }
            Token::Second2 | Token::Second1 => {
                let s = if matches!(tok, Token::Second2) {
                    read_exact_digits(value, &mut pos, 2).ok_or_else(err)?
                } else {
                    read_1_or_2_digits(value, &mut pos).ok_or_else(err)?
                };
                if s > 59 {
                    return Err(err());
                }
                second = Some(s);
                // If the next layout token is not FracZero/FracNine, Go allows optional
                // fractional seconds right after the seconds field when parsing!
                let next_is_frac = matches!(
                    tokens.get(tok_idx + 1),
                    Some(Token::FracZero { .. } | Token::FracNine { .. })
                );
                if !next_is_frac && matches!(bytes.get(pos), Some(b'.' | b',')) {
                    let next_digit = bytes.get(pos + 1).is_some_and(u8::is_ascii_digit);
                    if next_digit {
                        pos += 1;
                        nano = read_fractional_nanos(value, &mut pos, None).ok_or_else(err)?;
                    }
                }
            }
            Token::FracZero { sep, digits } => {
                if bytes.get(pos) != Some(&(*sep as u8)) {
                    return Err(err());
                }
                pos += 1;
                nano = read_fractional_nanos(value, &mut pos, Some(*digits)).ok_or_else(err)?;
            }
            Token::FracNine { sep, .. } => {
                // `.999999999` makes fractional seconds optional during parsing!
                if bytes.get(pos) == Some(&(*sep as u8))
                    && bytes.get(pos + 1).is_some_and(u8::is_ascii_digit)
                {
                    pos += 1;
                    nano = read_fractional_nanos(value, &mut pos, None).ok_or_else(err)?;
                }
            }
            Token::AmPmUpper | Token::AmPmLower => {
                let slice = value.get(pos..pos + 2).ok_or_else(err)?;
                if slice.eq_ignore_ascii_case("AM") {
                    is_pm = Some(false);
                    pos += 2;
                } else if slice.eq_ignore_ascii_case("PM") {
                    is_pm = Some(true);
                    pos += 2;
                } else {
                    return Err(err());
                }
            }
            Token::ZoneOffset {
                iso_z,
                colon,
                seconds,
                short,
            } => {
                if *iso_z && bytes.get(pos) == Some(&b'Z') {
                    pos += 1;
                    offset_secs = Some(0);
                } else {
                    let sign = match bytes.get(pos) {
                        Some(b'+') => {
                            pos += 1;
                            1i32
                        }
                        Some(b'-') => {
                            pos += 1;
                            -1i32
                        }
                        _ => return Err(err()),
                    };
                    let hh = i32::try_from(read_exact_digits(value, &mut pos, 2).ok_or_else(err)?)
                        .unwrap_or(i32::MAX);
                    if hh > 23 {
                        return Err(err());
                    }
                    let mut mm = 0i32;
                    let mut ss = 0i32;
                    if !*short {
                        if *colon {
                            if bytes.get(pos) != Some(&b':') {
                                return Err(err());
                            }
                            pos += 1;
                        }
                        mm = i32::try_from(read_exact_digits(value, &mut pos, 2).ok_or_else(err)?)
                            .unwrap_or(i32::MAX);
                        if mm > 59 {
                            return Err(err());
                        }
                        if *seconds {
                            if *colon {
                                if bytes.get(pos) != Some(&b':') {
                                    return Err(err());
                                }
                                pos += 1;
                            }
                            ss = i32::try_from(
                                read_exact_digits(value, &mut pos, 2).ok_or_else(err)?,
                            )
                            .unwrap_or(i32::MAX);
                            if ss > 59 {
                                return Err(err());
                            }
                        }
                    }
                    offset_secs = Some(sign * (hh * 3600 + mm * 60 + ss));
                }
            }
            Token::ZoneAbbr => {
                let start = pos;
                while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
                    pos += 1;
                }
                if pos == start {
                    return Err(err());
                }
                // Match Go CUE `time.Parse`: zone abbreviations are treated as UTC (offset 0).
                offset_secs = Some(0);
            }
        }
    }

    if pos != bytes.len() {
        return Err(err());
    }

    let mut final_hour = hour.unwrap_or(0);
    if let Some(pm) = is_pm {
        if hour12_flag {
            if pm {
                if final_hour < 12 {
                    final_hour += 12;
                }
            } else if final_hour == 12 {
                final_hour = 0;
            }
        }
    } else if hour12_flag && final_hour == 12 {
        // Without AM/PM marker, Go leaves 12 as 12 (or 0..11 as 0..11).
    }

    let final_year = year.unwrap_or(0);
    let final_month = month.unwrap_or(1);
    let final_day = day.unwrap_or(1);
    let final_min = minute.unwrap_or(0);
    let final_sec = second.unwrap_or(0);

    let nd = NaiveDate::from_ymd_opt(final_year, final_month, final_day).ok_or_else(err)?;
    let nt =
        NaiveTime::from_hms_nano_opt(final_hour, final_min, final_sec, nano).ok_or_else(err)?;
    let ndt = NaiveDateTime::new(nd, nt);

    let offset = FixedOffset::east_opt(offset_secs.unwrap_or(0)).ok_or_else(err)?;
    let dt = offset.from_local_datetime(&ndt).single().ok_or_else(err)?;
    Ok(dt.with_timezone(&Utc))
}

/// Formats a `DateTime<Utc>` as Go `time.RFC3339Nano` (`"2006-01-02T15:04:05.999999999Z"`).
#[must_use]
pub fn format_rfc3339_nano(dt: &DateTime<Utc>) -> String {
    let mut out = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    );
    let nanos = dt.nanosecond();
    if nanos != 0 {
        let mut frac = format!("{nanos:09}");
        while frac.ends_with('0') {
            frac.pop();
        }
        out.push('.');
        out.push_str(&frac);
    }
    out.push('Z');
    out
}

/// Formats a `DateTime<Utc>` according to a Go `layout` string.
#[must_use]
pub fn format_go_time(layout: &str, dt: &DateTime<Utc>) -> String {
    let tokens = tokenize_layout(layout);
    let mut out = String::new();
    for tok in tokens {
        match tok {
            Token::Literal(s) => out.push_str(&s),
            Token::Year4 => {
                let _ = write!(out, "{:04}", dt.year());
            }
            Token::Year2 => {
                let _ = write!(out, "{:02}", dt.year().rem_euclid(100));
            }
            Token::MonthFull => out.push_str(MONTHS_FULL[(dt.month() - 1) as usize]),
            Token::MonthAbbr => out.push_str(MONTHS_ABBR[(dt.month() - 1) as usize]),
            Token::Month2 => {
                let _ = write!(out, "{:02}", dt.month());
            }
            Token::Month1 => {
                let _ = write!(out, "{}", dt.month());
            }
            Token::WeekdayFull => {
                out.push_str(WEEKDAYS_FULL[dt.weekday().num_days_from_sunday() as usize]);
            }
            Token::WeekdayAbbr => {
                out.push_str(WEEKDAYS_ABBR[dt.weekday().num_days_from_sunday() as usize]);
            }
            Token::Day2 => {
                let _ = write!(out, "{:02}", dt.day());
            }
            Token::DaySpace => {
                let _ = write!(out, "{:2}", dt.day());
            }
            Token::Day1 => {
                let _ = write!(out, "{}", dt.day());
            }
            Token::Hour24 => {
                let _ = write!(out, "{:02}", dt.hour());
            }
            Token::Hour12Zero => {
                let h = match dt.hour() % 12 {
                    0 => 12,
                    v => v,
                };
                let _ = write!(out, "{h:02}");
            }
            Token::Hour12 => {
                let h = match dt.hour() % 12 {
                    0 => 12,
                    v => v,
                };
                let _ = write!(out, "{h}");
            }
            Token::Minute2 => {
                let _ = write!(out, "{:02}", dt.minute());
            }
            Token::Minute1 => {
                let _ = write!(out, "{}", dt.minute());
            }
            Token::Second2 => {
                let _ = write!(out, "{:02}", dt.second());
            }
            Token::Second1 => {
                let _ = write!(out, "{}", dt.second());
            }
            Token::FracZero { sep, digits } => {
                out.push(sep);
                let full = format!("{:09}", dt.nanosecond());
                if digits <= 9 {
                    out.push_str(&full[..digits]);
                } else {
                    out.push_str(&full);
                    for _ in 9..digits {
                        out.push('0');
                    }
                }
            }
            Token::FracNine { sep, digits } => {
                let nanos = dt.nanosecond();
                if nanos != 0 {
                    let full = format!("{nanos:09}");
                    let take = digits.min(9);
                    let mut slice = full[..take].to_string();
                    while slice.ends_with('0') {
                        slice.pop();
                    }
                    if !slice.is_empty() {
                        out.push(sep);
                        out.push_str(&slice);
                    }
                }
            }
            Token::AmPmUpper => out.push_str(if dt.hour() >= 12 { "PM" } else { "AM" }),
            Token::AmPmLower => out.push_str(if dt.hour() >= 12 { "pm" } else { "am" }),
            Token::ZoneOffset { iso_z, .. } => {
                if iso_z {
                    out.push('Z');
                } else {
                    out.push_str("+00:00");
                }
            }
            Token::ZoneAbbr => out.push_str("UTC"),
        }
    }
    out
}

/// Parses a Go `time.ParseDuration` string into nanoseconds (`i64`).
///
/// # Errors
///
/// Returns an error if parse go duration fails.
pub fn parse_go_duration(s: &str) -> Result<i64, ValidatorError> {
    let orig = s;
    let err = || {
        ValidatorError::new(
            BottomKind::EvalError,
            format!("time: invalid duration {orig:?}"),
        )
    };
    if s.is_empty() {
        return Err(err());
    }
    let mut rest = s;
    let mut neg = false;
    if let Some(r) = rest.strip_prefix('-') {
        neg = true;
        rest = r;
    } else if let Some(r) = rest.strip_prefix('+') {
        rest = r;
    }

    if rest == "0" {
        return Ok(0);
    }
    if rest.is_empty() {
        return Err(err());
    }

    let mut total: u128 = 0;
    while !rest.is_empty() {
        let mut has_int = false;
        let mut has_frac = false;
        let mut int_part: u128 = 0;
        let mut frac_part: u128 = 0;
        let mut frac_scale: u128 = 1;

        let bytes = rest.as_bytes();
        let mut idx = 0usize;

        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            has_int = true;
            int_part = int_part
                .checked_mul(10)
                .and_then(|v| v.checked_add(u128::from(bytes[idx] - b'0')))
                .ok_or_else(err)?;
            idx += 1;
        }
        if idx < bytes.len() && bytes[idx] == b'.' {
            idx += 1;
            let mut overflow_digits = false;
            while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                has_frac = true;
                if !overflow_digits {
                    if let Some(ns) = frac_scale.checked_mul(10)
                        && let Some(np) = frac_part
                            .checked_mul(10)
                            .and_then(|v| v.checked_add(u128::from(bytes[idx] - b'0')))
                    {
                        frac_scale = ns;
                        frac_part = np;
                    } else {
                        overflow_digits = true;
                    }
                }
                idx += 1;
            }
        }
        if !has_int && !has_frac {
            return Err(err());
        }

        let after_num = &rest[idx..];
        let unit_end = after_num
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(after_num.len());
        let unit_str = &after_num[..unit_end];
        if unit_str.is_empty() {
            return Err(err());
        }
        let unit_ns: u128 = match unit_str {
            "ns" => 1,
            "us" | "µs" | "μs" => 1_000,
            "ms" => 1_000_000,
            "s" => 1_000_000_000,
            "m" => 60 * 1_000_000_000,
            "h" => 3600 * 1_000_000_000,
            _ => return Err(err()),
        };
        rest = &after_num[unit_end..];

        let int_ns = int_part.checked_mul(unit_ns).ok_or_else(err)?;
        let frac_ns = (frac_part.checked_mul(unit_ns).ok_or_else(err)?) / frac_scale;
        total = total
            .checked_add(int_ns)
            .and_then(|t| t.checked_add(frac_ns))
            .ok_or_else(err)?;
    }

    if neg {
        if total > i128::from(i64::MIN).unsigned_abs() {
            return Err(err());
        }
        if total == i128::from(i64::MIN).unsigned_abs() {
            Ok(i64::MIN)
        } else {
            Ok(-i64::try_from(total).unwrap_or(i64::MAX))
        }
    } else if total > i64::MAX as u128 {
        Err(err())
    } else {
        Ok(i64::try_from(total).unwrap_or(i64::MAX))
    }
}

const SEC: u64 = 1_000_000_000;
const MIN: u64 = 60 * SEC;
const HOUR: u64 = 60 * MIN;

/// Formats nanoseconds as a Go `time.Duration.String()` (e.g. `"1h30m0s"`, `"500ms"`, `"0s"`).
#[must_use]
pub fn format_go_duration(d: i64) -> String {
    if d == 0 {
        return "0s".to_string();
    }
    let neg = d < 0;
    let mut u = d.unsigned_abs();
    let mut out = String::new();
    if neg {
        out.push('-');
    }

    if u < SEC {
        let (unit, scale) = if u < 1_000 {
            ("ns", 1u64)
        } else if u < 1_000_000 {
            ("µs", 1_000u64)
        } else {
            ("ms", 1_000_000u64)
        };
        let whole = u / scale;
        let rem = u % scale;
        let _ = write!(out, "{whole}");
        if rem != 0 {
            let width = match scale {
                1_000 => 3,
                1_000_000 => 6,
                _ => 0,
            };
            let mut frac = format!("{rem:0width$}");
            while frac.ends_with('0') {
                frac.pop();
            }
            out.push('.');
            out.push_str(&frac);
        }
        out.push_str(unit);
        return out;
    }

    let hours = u / HOUR;
    u %= HOUR;
    let mins = u / MIN;
    u %= MIN;
    let secs = u / SEC;
    let nanos = u % SEC;

    if hours > 0 {
        let _ = write!(out, "{hours}h");
    }
    if hours > 0 || mins > 0 {
        let _ = write!(out, "{mins}m");
    }
    let _ = write!(out, "{secs}");
    if nanos != 0 {
        let mut frac = format!("{nanos:09}");
        while frac.ends_with('0') {
            frac.pop();
        }
        out.push('.');
        out.push_str(&frac);
    }
    out.push('s');
    out
}

const MONTHS_FULL: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const MONTHS_ABBR: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS_FULL: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const WEEKDAYS_ABBR: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Full {
    Yes,
    No,
}

fn match_month_name(s: &str, full: Full) -> Option<(u32, usize)> {
    let full = matches!(full, Full::Yes);
    let table = if full { &MONTHS_FULL } else { &MONTHS_ABBR };
    for (idx, &name) in table.iter().enumerate() {
        if s.len() >= name.len() && s[..name.len()].eq_ignore_ascii_case(name) {
            return Some((u32::try_from(idx).unwrap_or(u32::MAX) + 1, name.len()));
        }
    }
    None
}

fn match_weekday_name(s: &str, full: Full) -> Option<usize> {
    let full = matches!(full, Full::Yes);
    let table = if full { &WEEKDAYS_FULL } else { &WEEKDAYS_ABBR };
    for &name in table {
        if s.len() >= name.len() && s[..name.len()].eq_ignore_ascii_case(name) {
            return Some(name.len());
        }
    }
    None
}

fn read_exact_digits(s: &str, pos: &mut usize, count: usize) -> Option<u32> {
    let slice = s.get(*pos..*pos + count)?;
    if !slice.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    *pos += count;
    slice.parse().ok()
}

fn read_1_or_2_digits(s: &str, pos: &mut usize) -> Option<u32> {
    let b0 = *s.as_bytes().get(*pos)?;
    if !b0.is_ascii_digit() {
        return None;
    }
    *pos += 1;
    let mut val = u32::from(b0 - b'0');
    if let Some(&b1) = s.as_bytes().get(*pos)
        && b1.is_ascii_digit()
    {
        *pos += 1;
        val = val * 10 + u32::from(b1 - b'0');
    }
    Some(val)
}

fn read_fractional_nanos(s: &str, pos: &mut usize, exact_digits: Option<usize>) -> Option<u32> {
    let bytes = s.as_bytes();
    let start = *pos;
    let mut count = 0usize;
    let mut nano: u32 = 0;
    let mut mul: u32 = 100_000_000;
    while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
        if let Some(limit) = exact_digits
            && count >= limit
        {
            break;
        }
        if count < 9 {
            nano += u32::from(bytes[*pos] - b'0') * mul;
            mul /= 10;
        }
        *pos += 1;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    if let Some(limit) = exact_digits
        && count != limit
    {
        *pos = start;
        return None;
    }
    Some(nano)
}
