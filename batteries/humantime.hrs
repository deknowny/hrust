// humantime battery: RFC 3339 timestamps and human-readable durations, a
// subset of the humantime crate's API written in the hrust subset.
// `format_rfc3339*` / `parse_rfc3339*` (UTC, years 1970..=9999),
// `format_duration` / `parse_duration`. Time itself comes from std:
// `SystemTime::now()` is the real clock under `--allow-time` and the
// deterministic virtual clock without it.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ------------------------------------------------------------------ timestamps

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampError {
    OutOfRange,
    InvalidDigit,
    InvalidFormat,
}

impl fmt::Display for TimestampError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            TimestampError::OutOfRange => f.write_str("numeric component is out of range"),
            TimestampError::InvalidDigit => f.write_str("bad character where digit is expected"),
            TimestampError::InvalidFormat => f.write_str("timestamp format is invalid"),
        }
    }
}

/// A `SystemTime` shown as RFC 3339 (`Display`); `precision`: 0 smart, 1 s, 2 ms, 3 us, 4 ns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rfc3339Timestamp {
    time: SystemTime,
    precision: u8,
}

impl Rfc3339Timestamp {
    pub fn get_ref(&self) -> &SystemTime {
        &self.time
    }
}

fn is_leap(y: u64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

fn days_in_month(y: u64, m: u64) -> u64 {
    match m {
        2 => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl fmt::Display for Rfc3339Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let dur = match self.time.duration_since(UNIX_EPOCH) {
            Ok(d) => d,
            Err(_) => panic!("all times should be after the epoch"),
        };
        let secs = dur.as_secs();
        let nanos = dur.subsec_nanos();
        if secs > 253402300799 {
            panic!("all times should be before year 10000");
        }
        let mut days = secs / 86400;
        let rem = secs % 86400;
        let mut year = 1970;
        loop {
            let len = if is_leap(year) { 366 } else { 365 };
            if days < len {
                break;
            }
            days -= len;
            year += 1;
        }
        let mut month = 1;
        loop {
            let len = days_in_month(year, month);
            if days < len {
                break;
            }
            days -= len;
            month += 1;
        }
        write!(f, "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", year, month, days + 1, rem / 3600, rem / 60 % 60, rem % 60)?;
        match self.precision {
            0 => {
                if nanos != 0 {
                    write!(f, ".{:09}", nanos)?;
                }
            }
            1 => {}
            2 => write!(f, ".{:03}", nanos / 1_000_000)?,
            3 => write!(f, ".{:06}", nanos / 1_000)?,
            _ => write!(f, ".{:09}", nanos)?,
        }
        f.write_str("Z")
    }
}

/// RFC 3339 with the fraction only when it is not zero (nanoseconds).
pub fn format_rfc3339(system_time: SystemTime) -> Rfc3339Timestamp {
    Rfc3339Timestamp { time: system_time, precision: 0 }
}
pub fn format_rfc3339_seconds(system_time: SystemTime) -> Rfc3339Timestamp {
    Rfc3339Timestamp { time: system_time, precision: 1 }
}
pub fn format_rfc3339_millis(system_time: SystemTime) -> Rfc3339Timestamp {
    Rfc3339Timestamp { time: system_time, precision: 2 }
}
pub fn format_rfc3339_micros(system_time: SystemTime) -> Rfc3339Timestamp {
    Rfc3339Timestamp { time: system_time, precision: 3 }
}
pub fn format_rfc3339_nanos(system_time: SystemTime) -> Rfc3339Timestamp {
    Rfc3339Timestamp { time: system_time, precision: 4 }
}

fn two_digits(b: &[u8], k: usize) -> Result<u64, TimestampError> {
    let (x, y) = (b[k], b[k + 1]);
    if !x.is_ascii_digit() || !y.is_ascii_digit() {
        return Err(TimestampError::InvalidDigit);
    }
    Ok(((x - b'0') * 10 + (y - b'0')) as u64)
}

fn parse_ts(s: &str, weak: bool) -> Result<SystemTime, TimestampError> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return Err(TimestampError::InvalidFormat);
    }
    let sep_ok = b[10] == b'T' || (weak && b[10] == b' ');
    if b[4] != b'-' || b[7] != b'-' || !sep_ok || b[13] != b':' || b[16] != b':' {
        return Err(TimestampError::InvalidFormat);
    }
    let year = two_digits(b, 0)? * 100 + two_digits(b, 2)?;
    let month = two_digits(b, 5)?;
    let day = two_digits(b, 8)?;
    let hour = two_digits(b, 11)?;
    let minute = two_digits(b, 14)?;
    let second = two_digits(b, 17)?;
    let mut nanos: u64 = 0;
    let mut k = 19;
    if k < b.len() && b[k] == b'.' {
        k += 1;
        let start = k;
        while k < b.len() && b[k].is_ascii_digit() {
            if k - start < 9 {
                nanos = nanos * 10 + (b[k] - b'0') as u64;
            }
            k += 1;
        }
        if k == start {
            return Err(TimestampError::InvalidDigit);
        }
        let mut digits = k - start;
        while digits < 9 {
            nanos *= 10;
            digits += 1;
        }
    }
    if k == b.len() {
        if !weak {
            return Err(TimestampError::InvalidFormat);
        }
    } else if k + 1 == b.len() && b[k] == b'Z' {
    } else {
        return Err(TimestampError::InvalidFormat);
    }
    if year < 1970 || hour > 23 || minute > 59 || second > 60 {
        return Err(TimestampError::OutOfRange);
    }
    if month < 1 || month > 12 || day < 1 || day > days_in_month(year, month) {
        return Err(TimestampError::OutOfRange);
    }
    let mut days = 0;
    for y in 1970..year {
        days += if is_leap(y) { 366 } else { 365 };
    }
    for m in 1..month {
        days += days_in_month(year, m);
    }
    days += day - 1;
    let secs = days * 86400 + hour * 3600 + minute * 60 + second;
    Ok(UNIX_EPOCH + Duration::new(secs, nanos as u32))
}

/// Parse `YYYY-MM-DDTHH:MM:SS[.frac]Z` (UTC only).
pub fn parse_rfc3339(s: &str) -> Result<SystemTime, TimestampError> {
    parse_ts(s, false)
}

/// Like `parse_rfc3339`, also accepting a space for `T` and no `Z`.
pub fn parse_rfc3339_weak(s: &str) -> Result<SystemTime, TimestampError> {
    parse_ts(s, true)
}

// ------------------------------------------------------------------ durations

/// A `Duration` shown as `1day 2h 3m 4s 5ms` (`Display`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormattedDuration {
    d: Duration,
}

impl FormattedDuration {
    pub fn get_ref(&self) -> &Duration {
        &self.d
    }
}

fn item(f: &mut fmt::Formatter, started: &mut bool, name: &str, plural: bool, value: u64) -> fmt::Result {
    if value > 0 {
        if *started {
            f.write_str(" ")?;
        }
        write!(f, "{}{}", value, name)?;
        if plural && value > 1 {
            f.write_str("s")?;
        }
        *started = true;
    }
    Ok(())
}

impl fmt::Display for FormattedDuration {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let secs = self.d.as_secs();
        let nanos = self.d.subsec_nanos() as u64;
        if secs == 0 && nanos == 0 {
            return f.write_str("0s");
        }
        let years = secs / 31_557_600;
        let ydays = secs % 31_557_600;
        let months = ydays / 2_630_016;
        let mdays = ydays % 2_630_016;
        let days = mdays / 86400;
        let day_secs = mdays % 86400;
        let mut started = false;
        item(f, &mut started, "year", true, years)?;
        item(f, &mut started, "month", true, months)?;
        item(f, &mut started, "day", true, days)?;
        item(f, &mut started, "h", false, day_secs / 3600)?;
        item(f, &mut started, "m", false, day_secs % 3600 / 60)?;
        item(f, &mut started, "s", false, day_secs % 60)?;
        item(f, &mut started, "ms", false, nanos / 1_000_000)?;
        item(f, &mut started, "us", false, nanos / 1000 % 1000)?;
        item(f, &mut started, "ns", false, nanos % 1000)?;
        Ok(())
    }
}

pub fn format_duration(val: Duration) -> FormattedDuration {
    FormattedDuration { d: val }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DurationError {
    InvalidCharacter(usize),
    NumberExpected(usize),
    UnknownUnit { start: usize, end: usize, unit: String, value: u64 },
    NumberOverflow,
    Empty,
}

impl fmt::Display for DurationError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            DurationError::InvalidCharacter(offset) => write!(f, "invalid character at {}", offset),
            DurationError::NumberExpected(offset) => write!(f, "expected number at {}", offset),
            DurationError::UnknownUnit { unit, value, .. } => {
                if unit.is_empty() {
                    write!(f, "time unit needed, for example {0}sec or {0}ms", value)
                } else {
                    write!(
                        f,
                        "unknown time unit {:?}, supported units: ns, us/µs, ms, sec, min, hours, days, weeks, months, years (and few variations)",
                        unit
                    )
                }
            }
            DurationError::NumberOverflow => {
                f.write_str("number is too large or cannot be represented without a lack of precision (values below 1ns are not supported)")
            }
            DurationError::Empty => f.write_str("value was empty"),
        }
    }
}

/// One unit as (seconds, nanoseconds factor for sub-second units), or `None`.
fn unit_of(unit: &str) -> Option<(u64, u64)> {
    Some(match unit {
        "nanos" | "nsec" | "ns" => (0, 1),
        "usec" | "us" | "µs" => (0, 1000),
        "millis" | "msec" | "ms" => (0, 1_000_000),
        "seconds" | "second" | "secs" | "sec" | "s" => (1, 0),
        "minutes" | "minute" | "min" | "mins" | "m" => (60, 0),
        "hours" | "hour" | "hr" | "hrs" | "h" => (3600, 0),
        "days" | "day" | "d" => (86400, 0),
        "weeks" | "week" | "w" => (7 * 86400, 0),
        "months" | "month" | "M" => (2_630_016, 0),
        "years" | "year" | "y" => (31_557_600, 0),
        _ => return None,
    })
}

/// Parse `1h 30m`, `2days`, `15min 2s`, `1.5s`, `100ms`, ...
pub fn parse_duration(s: &str) -> Result<Duration, DurationError> {
    let cs: Vec<(usize, char)> = s.char_indices().collect();
    let mut k = 0;
    let mut secs: u64 = 0;
    let mut nanos: u64 = 0;
    let mut any = false;
    loop {
        while k < cs.len() && cs[k].1.is_whitespace() {
            k += 1;
        }
        if k >= cs.len() {
            break;
        }
        let off = cs[k].0;
        if !cs[k].1.is_ascii_digit() {
            return Err(DurationError::NumberExpected(off));
        }
        // a number with an optional fraction (up to 9 digits are kept)
        let mut int: u64 = 0;
        while k < cs.len() && cs[k].1.is_ascii_digit() {
            let d = cs[k].1 as u64 - '0' as u64;
            int = match int.checked_mul(10).and_then(|x| x.checked_add(d)) {
                Some(v) => v,
                None => return Err(DurationError::NumberOverflow),
            };
            k += 1;
        }
        let mut frac: u64 = 0;
        let mut scale: u64 = 1;
        if k < cs.len() && cs[k].1 == '.' {
            k += 1;
            while k < cs.len() && cs[k].1.is_ascii_digit() {
                if scale < 1_000_000_000 {
                    frac = frac * 10 + (cs[k].1 as u64 - '0' as u64);
                    scale *= 10;
                }
                k += 1;
            }
        }
        while k < cs.len() && cs[k].1.is_whitespace() {
            k += 1;
        }
        let ustart = if k < cs.len() { cs[k].0 } else { s.len() };
        while k < cs.len() && cs[k].1.is_alphabetic() {
            k += 1;
        }
        let uend = if k < cs.len() { cs[k].0 } else { s.len() };
        if k < cs.len() && !cs[k].1.is_whitespace() && !cs[k].1.is_ascii_digit() {
            return Err(DurationError::InvalidCharacter(cs[k].0));
        }
        let unit = &s[ustart..uend];
        let (us, un) = match unit_of(unit) {
            Some(u) => u,
            None => {
                return Err(DurationError::UnknownUnit { start: ustart, end: uend, unit: unit.to_string(), value: int });
            }
        };
        if us > 0 {
            let whole = match int.checked_mul(us).and_then(|x| x.checked_add(secs)) {
                Some(v) => v,
                None => return Err(DurationError::NumberOverflow),
            };
            secs = whole;
            let part = frac * us;
            secs += part / scale;
            nanos += part % scale * 1_000_000_000 / scale;
        } else {
            let per = 1_000_000_000 / un;
            secs = match secs.checked_add(int / per) {
                Some(v) => v,
                None => return Err(DurationError::NumberOverflow),
            };
            nanos += int % per * un + frac * un / scale;
        }
        secs += nanos / 1_000_000_000;
        nanos %= 1_000_000_000;
        any = true;
    }
    if !any {
        return Err(DurationError::Empty);
    }
    Ok(Duration::new(secs, nanos as u32))
}
