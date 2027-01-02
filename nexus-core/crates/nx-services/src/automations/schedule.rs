//! When an automation is due: `every: 30m` intervals, 5-field cron, or `at: 2027-01-02 17:00` for a one-off reminder,
//! in local time, at minute resolution for cron and `at`.
//!
//! Durations are `<n><unit>` with unit `s`, `m`, `h` or `d` (`90s`, `30m`, `6h`, `1d`); intervals shorter than a
//! minute are refused. Cron fields are minute, hour, day of month, month and day of week (0 or 7 is Sunday) and accept
//! `*`, numbers, lists (`1,15`), ranges (`1-5`) and steps (`*/15`, `0-30/10`). As in cron, when both day fields are
//! restricted a day matches either one.

use nx_base::compat::{py_repr, py_strip};
use serde_json::Value;

use crate::util::{civil_from_days, py_int};

pub const MIN_INTERVAL_SECONDS: u64 = 60;
/// Five years: covers Feb 29 and other rare days.
const MAX_CRON_SEARCH_MINUTES: u32 = 366 * 24 * 60 * 5;

const FIELDS: [(&str, i64, i64); 5] =
    [("minute", 0, 59), ("hour", 0, 23), ("day of month", 1, 31), ("month", 1, 12), ("day of week", 0, 7)];

/// Seconds in a duration such as `30m`.
pub fn parse_duration(value: &Value) -> Result<u64, String> {
    let Some(text) = value.as_str() else { return Err("a duration is a string such as 30m, 6h or 1d".into()) };
    let bad = || format!("bad duration {}; use a number and s, m, h or d, such as 30m", py_repr(text));
    let body = py_strip(text);
    let mut chars = body.chars();
    let unit = match chars.next_back() {
        Some('s') => 1,
        Some('m') => 60,
        Some('h') => 3600,
        Some('d') => 86400,
        _ => return Err(bad()),
    };
    let number = py_strip(chars.as_str());
    if number.starts_with(['+', '-']) || number.contains('_') {
        return Err(bad());
    }
    let number = py_int(number).filter(|n| *n > 0).ok_or_else(bad)?;
    u64::try_from(number).ok().and_then(|n| n.checked_mul(unit)).ok_or_else(bad)
}

/// A local `YYYY-MM-DD HH:MM`, with `:SS` where the second matters, as an instant.
pub fn parse_moment(value: &Value) -> Result<f64, String> {
    let bad = || "at must be a local date and time such as \"2027-01-02 17:00\"".to_owned();
    let text = py_strip(value.as_str().ok_or_else(bad)?);
    let (text, second) = match text.get(16..) {
        Some(rest) if rest.len() == 3 && rest.starts_with(':') => {
            let second = rest[1..].parse::<i64>().ok().filter(|s| (0..60).contains(s) && !rest.contains(['+', '-']));
            (&text[..16], second.ok_or_else(bad)?)
        }
        _ => (text, 0),
    };
    let number = |range: std::ops::Range<usize>| {
        text.get(range).filter(|part| part.bytes().all(|b| b.is_ascii_digit())).and_then(|part| part.parse::<i64>().ok())
    };
    let marks = [(4, b'-'), (7, b'-'), (10, b' '), (13, b':')];
    if text.len() != 16 || marks.iter().any(|(at, mark)| text.as_bytes()[*at] != *mark) {
        return Err(bad());
    }
    let parts = [number(0..4), number(5..7), number(8..10), number(11..13), number(14..16)];
    let [Some(year), Some(month), Some(day), Some(hour), Some(minute)] = parts else { return Err(bad()) };
    if !(1970..=9999).contains(&year) || hour > 23 || minute > 59 {
        return Err(bad());
    }
    // The day is found by its own inverse, so a date that does not exist is refused.
    let near = (year - 1970) * 365 + (year - 1969) / 4 + (month - 1) * 30 + day - 1;
    let days = (near - 40..=near + 40).find(|days| civil_from_days(*days) == (year, month, day)).ok_or_else(bad)?;
    Ok(from_local(days * 86400 + hour * 3600 + minute * 60 + second) as f64)
}

/// A set of small numbers, as a bit mask.
fn field(text: &str, name: &str, low: i64, high: i64) -> Result<u64, String> {
    let mut values = 0u64;
    for part in text.split(',') {
        let (body, step_text) = part.split_once('/').unwrap_or((part, ""));
        let step = if step_text.is_empty() {
            1
        } else {
            py_int(step_text).ok_or_else(|| format!("cron {name}: bad step {}", py_repr(step_text)))?
        };
        if step <= 0 {
            return Err(format!("cron {name}: step must be positive"));
        }
        let (start, end) = if body == "*" {
            (low, high)
        } else if let Some((a, b)) = body.split_once('-') {
            match (py_int(a), py_int(b)) {
                (Some(a), Some(b)) => (a, b),
                _ => return Err(format!("cron {name}: bad range {}", py_repr(body))),
            }
        } else {
            let start = py_int(body).ok_or_else(|| format!("cron {name}: bad value {}", py_repr(body)))?;
            (start, if step_text.is_empty() { start } else { high })
        };
        if !((low..=high).contains(&start) && (low..=high).contains(&end)) || start > end {
            return Err(format!("cron {name}: {} is outside {low}-{high}", py_repr(part)));
        }
        let mut value = start;
        while value <= end {
            values |= 1 << value;
            value = value.saturating_add(step);
        }
    }
    Ok(values)
}

fn has(set: u64, value: i64) -> bool {
    set & (1 << value) != 0
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cron {
    pub text: String,
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    /// 0 = Sunday.
    weekdays: u64,
    any_day: bool,
    any_weekday: bool,
}

impl Cron {
    pub fn parse(value: &Value) -> Result<Cron, String> {
        let Some(text) = value.as_str() else { return Err("cron must be a string such as \"*/30 * * * *\"".into()) };
        let parts: Vec<&str> = text.split(nx_base::compat::is_py_space).filter(|p| !p.is_empty()).collect();
        if parts.len() != 5 {
            return Err("cron needs five fields: minute hour day-of-month month day-of-week".into());
        }
        let mut sets = [0u64; 5];
        for ((set, part), (name, low, high)) in sets.iter_mut().zip(&parts).zip(FIELDS) {
            *set = field(part, name, low, high)?;
        }
        let [minutes, hours, days, months, mut weekdays] = sets;
        if has(weekdays, 7) {
            weekdays = (weekdays & !(1 << 7)) | 1;
        }
        Ok(Cron {
            text: text.to_owned(),
            minutes,
            hours,
            days,
            months,
            weekdays,
            any_day: parts[2] == "*",
            any_weekday: parts[4] == "*",
        })
    }

    pub fn weekdays(&self) -> Vec<i64> {
        (0..7).filter(|d| has(self.weekdays, *d)).collect()
    }

    fn day_ok(&self, days_since_epoch: i64, day: i64) -> bool {
        let day = has(self.days, day);
        // 1970-01-01 was a Thursday.
        let weekday = has(self.weekdays, (days_since_epoch + 4).rem_euclid(7));
        match (self.any_day, self.any_weekday) {
            (true, true) => true,
            (true, false) => weekday,
            (false, true) => day,
            (false, false) => day || weekday,
        }
    }

    /// Whether `wall` is a local wall-clock moment (on a whole minute) this cron selects.
    pub fn matches_local(&self, wall: i64) -> bool {
        if wall.rem_euclid(60) != 0 {
            return false;
        }
        let days = wall.div_euclid(86400);
        let (_, month, day) = civil_from_days(days);
        if !has(self.months, month) || !self.day_ok(days, day) {
            return false;
        }
        let of_day = wall.rem_euclid(86400);
        has(self.hours, of_day / 3600) && has(self.minutes, of_day / 60 % 60)
    }

    /// The first matching minute strictly after `moment`, both as local wall-clock seconds (a naive datetime
    /// counted as if it were UTC).
    pub fn next_after(&self, moment: i64) -> Result<i64, String> {
        let mut candidate = moment.div_euclid(60) * 60 + 60;
        for _ in 0..MAX_CRON_SEARCH_MINUTES {
            let days = candidate.div_euclid(86400);
            let (_, month, day) = civil_from_days(days);
            if !has(self.months, month) || !self.day_ok(days, day) {
                candidate = (days + 1) * 86400;
                continue;
            }
            let of_day = candidate.rem_euclid(86400);
            if !has(self.hours, of_day / 3600) {
                candidate = (candidate.div_euclid(3600) + 1) * 3600;
                continue;
            }
            if has(self.minutes, of_day / 60 % 60) {
                return Ok(candidate);
            }
            candidate += 60;
        }
        Err(format!("cron {} never matches", py_repr(&self.text)))
    }
}

/// UTC offset in seconds at an instant, from the process's time zone.
fn offset_at(epoch: i64) -> i64 {
    let seconds = epoch as libc::time_t;
    // SAFETY: `tm` is plain data and `localtime_r` writes only into it.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut tm);
        tm.tm_gmtoff as i64
    }
}

/// `datetime.fromtimestamp(epoch)` as wall-clock seconds (whole seconds).
pub fn to_local(epoch: f64) -> i64 {
    // Microseconds round half to even, which may carry into the next second.
    let floor = epoch.floor();
    let carry = i64::from(((epoch - floor) * 1e6).round_ties_even() >= 1e6);
    let whole = floor as i64 + carry;
    whole + offset_at(whole)
}

/// CPython's `datetime.timestamp()` of a naive time with `fold=0`: an ambiguous time is the earlier instant, a
/// skipped one is moved forward.
pub fn from_local(wall: i64) -> i64 {
    let local = |u: i64| u + offset_at(u);
    let a = local(wall) - wall;
    let u1 = wall - a;
    let t1 = local(u1);
    let b = if t1 == wall {
        let u2 = u1 - 86400;
        let b = local(u2) - u2;
        if a == b {
            return u1;
        }
        b
    } else {
        t1 - u1
    };
    let u2 = wall - b;
    if local(u2) == wall {
        return u2;
    }
    if t1 == wall {
        return u1;
    }
    u1.max(u2)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Schedule {
    /// Seconds.
    Every(u64),
    Cron(Cron),
    /// Once, at this instant: a reminder.
    At(f64),
}

impl Schedule {
    /// `every` and `cron` as read from a file; null is absent.
    pub fn parse(every: &Value, cron: &Value) -> Result<Schedule, String> {
        if every.is_null() == cron.is_null() {
            return Err("set exactly one of every (such as 30m) or cron".into());
        }
        if !every.is_null() {
            let seconds = parse_duration(every)?;
            if seconds < MIN_INTERVAL_SECONDS {
                return Err("every must be at least 1m".into());
            }
            return Ok(Schedule::Every(seconds));
        }
        let parsed = Cron::parse(cron)?;
        parsed.next_after(to_local(nx_base::time::now()))?; // refuses a cron that never matches
        Ok(Schedule::Cron(parsed))
    }

    pub fn describe(&self) -> String {
        match self {
            Schedule::Cron(cron) => format!("cron {}", cron.text),
            Schedule::At(at) => format!("once at {}", nx_base::time::local_strftime("%Y-%m-%d %H:%M", *at)),
            Schedule::Every(seconds) => [("d", 86400), ("h", 3600), ("m", 60)]
                .iter()
                .find(|(_, size)| seconds % size == 0)
                .map_or_else(|| format!("every {seconds}s"), |(unit, size)| format!("every {}{unit}", seconds / size)),
        }
    }

    /// The next due time after `now`. An interval keeps its phase from `anchor` (the last scheduled time) when
    /// that is still ahead; a missed point is never replayed, so the result is always after `now`.
    pub fn next_after(&self, now: f64, anchor: Option<f64>) -> Result<f64, String> {
        match self {
            Schedule::Cron(cron) => Ok(from_local(cron.next_after(to_local(now))?) as f64),
            Schedule::At(at) => Ok(*at),
            Schedule::Every(seconds) => {
                let interval = *seconds as f64;
                let Some(anchor) = anchor else { return Ok(now + interval) };
                let due = anchor + interval;
                if due > now {
                    return Ok(due);
                }
                // Python's float `//`.
                let gap = now - anchor;
                let skipped = ((gap - (gap % interval)) / interval).round();
                Ok(anchor + (skipped + 1.0) * interval)
            }
        }
    }
}
