//! The time formats Core writes. Times are `f64` seconds since the Unix epoch, as Python's `time.time()`.

use std::ffi::CString;
use std::time::{SystemTime, UNIX_EPOCH};

/// `time.time()`.
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Whole seconds and microseconds, rounded half to even as `datetime.fromtimestamp` does.
fn split(epoch: f64) -> (i64, u32) {
    let mut seconds = epoch.floor();
    let mut micros = ((epoch - seconds) * 1e6).round_ties_even();
    if micros >= 1e6 {
        seconds += 1.0;
        micros -= 1e6;
    }
    (seconds as i64, micros as u32)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `YYYY-MM-DDTHH:MM:SS` in UTC.
fn utc_base(seconds: i64) -> String {
    let (y, m, d) = civil_from_days(seconds.div_euclid(86400));
    let s = seconds.rem_euclid(86400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// `isoformat(timespec="seconds")` in UTC: `2026-01-02T03:04:05+00:00`.
pub fn utc_seconds(epoch: f64) -> String {
    format!("{}+00:00", utc_base(split(epoch).0))
}

/// `isoformat()` with `Z`: microseconds appear only when non-zero.
pub fn utc_z(epoch: f64) -> String {
    let (s, us) = split(epoch);
    if us == 0 { format!("{}Z", utc_base(s)) } else { format!("{}.{us:06}Z", utc_base(s)) }
}

/// `isoformat(timespec="milliseconds")` with `Z` (truncated, not rounded).
pub fn utc_millis_z(epoch: f64) -> String {
    let (s, us) = split(epoch);
    format!("{}.{:03}Z", utc_base(s), us / 1000)
}

/// `strftime("%Y%m%dT%H%M%SZ")` in UTC.
pub fn utc_compact(epoch: f64) -> String {
    let mut text = utc_base(split(epoch).0).replace(['-', ':'], "");
    text.push('Z');
    text
}

fn local_tm(epoch: f64) -> libc::tm {
    let seconds = split(epoch).0 as libc::time_t;
    // SAFETY: `tm` is plain data and `localtime_r` writes only into it.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut tm);
        tm
    }
}

/// `time.strftime(format, time.localtime(epoch))`, e.g. `%Y%m%d-%H%M%S`.
pub fn local_strftime(format: &str, epoch: f64) -> String {
    let tm = local_tm(epoch);
    let Ok(format) = CString::new(format) else { return String::new() };
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer length is passed and both strings are NUL terminated.
    let n = unsafe { libc::strftime(buffer.as_mut_ptr().cast(), buffer.len(), format.as_ptr(), &tm) };
    String::from_utf8_lossy(&buffer[..n]).into_owned()
}

/// `datetime.fromtimestamp(epoch).astimezone().isoformat(timespec=...)`; `seconds` false gives minutes.
pub fn local_iso(epoch: f64, seconds: bool) -> String {
    let tm = local_tm(epoch);
    let format = if seconds { "%Y-%m-%dT%H:%M:%S" } else { "%Y-%m-%dT%H:%M" };
    let offset = tm.tm_gmtoff;
    let sign = if offset < 0 { '-' } else { '+' };
    let o = offset.abs();
    format!("{}{sign}{:02}:{:02}", local_strftime(format, epoch), o / 3600, o / 60 % 60)
}

/// `datetime.fromisoformat(text).timestamp()` for `YYYY-MM-DD[(T| )HH[:MM[:SS[.f]]]][Z|±HH[:MM]]`.
/// Without an offset the time is local.
pub fn parse_iso(text: &str) -> Option<f64> {
    fn number(s: &str, range: std::ops::RangeInclusive<i64>) -> Option<i64> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok().filter(|v| range.contains(v))
    }
    let date = text.get(..10)?;
    let bytes = date.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let (y, m, d) = (number(&date[..4], 1..=9999)?, number(&date[5..7], 1..=12)?, number(&date[8..], 1..=31)?);
    let days = days_from_civil(y, m, d);
    if civil_from_days(days) != (y, m, d) {
        return None;
    }
    let mut rest = &text[10..];
    if !rest.is_empty() {
        let mut chars = rest.chars();
        chars.next();
        rest = chars.as_str();
        if rest.is_empty() {
            return None;
        }
    }
    let mut offset = None;
    if let Some(stripped) = rest.strip_suffix('Z') {
        (rest, offset) = (stripped, Some(0));
    } else if let Some(at) = rest.find(['+', '-']) {
        let (time, zone) = rest.split_at(at);
        let digits = zone[1..].replace(':', "");
        let hours = number(digits.get(..2)?, 0..=23)?;
        let minutes = if digits.len() == 2 { 0 } else { number(digits.get(2..)?, 0..=59)? };
        let value = hours * 3600 + minutes * 60;
        (rest, offset) = (time, Some(if zone.starts_with('-') { -value } else { value }));
    }
    let (clock, fraction) = match rest.split_once(['.', ',']) {
        Some((c, f)) => (c, format!("0.{f}").parse::<f64>().ok()?),
        None => (rest, 0.0),
    };
    let mut parts = [0i64; 3];
    if !clock.is_empty() {
        for (i, part) in clock.split(':').enumerate() {
            *parts.get_mut(i)? = number(part, 0..=if i == 0 { 23 } else { 59 })?;
        }
    }
    let [h, min, s] = parts;
    let seconds = match offset {
        Some(offset) => days * 86400 + h * 3600 + min * 60 + s - offset,
        None => {
            // SAFETY: `tm` is plain data; `mktime` only reads and normalizes it.
            unsafe {
                let mut tm: libc::tm = std::mem::zeroed();
                tm.tm_year = (y - 1900) as i32;
                tm.tm_mon = (m - 1) as i32;
                tm.tm_mday = d as i32;
                tm.tm_hour = h as i32;
                tm.tm_min = min as i32;
                tm.tm_sec = s as i32;
                tm.tm_isdst = -1;
                libc::mktime(&mut tm) as i64
            }
        }
    };
    Some(seconds as f64 + fraction)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_python_vectors() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!("../tests/fixtures/vectors.json")).unwrap();
        for case in vectors["time"].as_array().unwrap() {
            let epoch = case["epoch"].as_f64().unwrap();
            assert_eq!(utc_seconds(epoch), case["seconds"].as_str().unwrap());
            assert_eq!(utc_z(epoch), case["z"].as_str().unwrap());
            assert_eq!(utc_millis_z(epoch), case["millis"].as_str().unwrap());
            assert_eq!(utc_compact(epoch), case["compact"].as_str().unwrap());
            let back = parse_iso(case["z"].as_str().unwrap()).unwrap();
            assert!((back - epoch).abs() < 2e-6);
        }
        assert_eq!(parse_iso("2026-01-02T03:04:05+01:30"), parse_iso("2026-01-02T01:34:05Z"));
        assert!(parse_iso("2026-02-30").is_none());
    }
}
