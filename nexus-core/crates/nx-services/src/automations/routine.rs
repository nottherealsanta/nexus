//! Routine files: a General agent's lines under `~/.nexus/automations/<agent>-<routine>.md`.
//!
//! Each routine file is an ordinary global automation with `general_agent`; its body is one line per request,
//! `- YYYY-MM-DD · <line>`. These helpers keep the hand-written lines and frontmatter of a file and never
//! rewrite it as a whole.
//!
//! A one-off reminder is a file of its own, `<agent>-once-<id>.md` with `at` instead of `cron`. No model runs for it:
//! its line is told at its time and the file is deleted.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use nx_base::compat::py_strip;
use serde_json::Value;

use super::files;
use super::schedule::{Schedule, parse_duration, parse_moment};
use super::store::{AutomationStore, Set};

pub const MAX_LINE_CHARS: usize = 300;
pub const FIT_MINUTES: i64 = 30;
/// A reminder told later than this says so.
const LATE_REMINDER_SECONDS: f64 = 300.0;

#[derive(Clone, Debug, PartialEq)]
pub struct RoutineLine {
    pub id: String,
    pub routine: String,
    pub time: String,
    pub day: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AddPlan {
    pub agent_id: String,
    pub routine: String,
    pub stem: String,
    pub path: PathBuf,
    pub time: String,
    pub create: bool,
    pub body_line: String,
    pub line: String,
}

struct RoutineFile {
    routine: String,
    stem: String,
    time: Option<(u32, u32)>,
    /// A one-off reminder's `YYYY-MM-DD HH:MM`.
    at: Option<String>,
    text: String,
    body_start: usize,
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn today() -> String {
    nx_base::time::local_strftime("%Y-%m-%d", now())
}

/// Offset where the body starts in a file with `---` frontmatter.
fn body_start(text: &str) -> Result<usize, String> {
    let rest = text.strip_prefix("---\n").ok_or_else(|| "missing frontmatter (--- ... ---)".to_owned())?;
    let end = rest.find("\n---").ok_or_else(|| "missing frontmatter (--- ... ---)".to_owned())?;
    let mut at = 4 + end + 4;
    if text[at..].starts_with('\n') {
        at += 1;
    }
    Ok(at)
}

fn hm_text(hm: (u32, u32)) -> String {
    format!("{:02}:{:02}", hm.0, hm.1)
}

fn cron_hm(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.split_whitespace();
    let minute: u32 = parts.next()?.parse().ok()?;
    let hour: u32 = parts.next()?.parse().ok()?;
    (minute < 60 && hour < 24 && parts.next() == Some("*") && parts.next() == Some("*") && parts.next() == Some("*"))
        .then_some((hour, minute))
}

fn parse_hm(value: &Value) -> Result<Option<(u32, u32)>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => {
            let text = py_strip(text);
            if text.is_empty() {
                return Ok(None);
            }
            let bad = || "time must be HH:MM in 24-hour local time, such as 19:00".to_owned();
            let (h, m) = text.split_once(':').ok_or_else(bad)?;
            if h.is_empty() || m.len() != 2 || !h.chars().all(|c| c.is_ascii_digit()) || !m.chars().all(|c| c.is_ascii_digit()) {
                return Err(bad());
            }
            let hour: u32 = h.parse().map_err(|_| bad())?;
            let minute: u32 = m.parse().map_err(|_| bad())?;
            (hour < 24 && minute < 60).then_some((hour, minute)).map(Some).ok_or_else(bad)
        }
        _ => Err("time must be HH:MM in 24-hour local time, such as 19:00".into()),
    }
}

fn minutes(hm: (u32, u32)) -> i64 {
    i64::from(hm.0) * 60 + i64::from(hm.1)
}

fn fits(a: (u32, u32), b: (u32, u32)) -> bool {
    let diff = (minutes(a) - minutes(b)).abs() % (24 * 60);
    diff.min(24 * 60 - diff) <= FIT_MINUTES
}

fn read_file(path: PathBuf, stem: String, agent_id: &str) -> Result<RoutineFile, String> {
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let body = body_start(&text)?;
    let meta = {
        let (meta, _) = files::split_frontmatter(&text)?;
        meta
    };
    if meta.get("general_agent").and_then(Value::as_str) != Some(agent_id) {
        return Err("not a routine of this agent".into());
    }
    let time = meta.get("cron").and_then(Value::as_str).and_then(cron_hm);
    let at = meta.get("at").and_then(Value::as_str).map(|at| py_strip(at).to_owned());
    let routine = stem.strip_prefix(&format!("{agent_id}-")).unwrap_or(&stem).to_owned();
    files::parse_file(&path, "global", None, None)?;
    Ok(RoutineFile { routine, stem, time, at, text, body_start: body })
}

fn routines(agent_id: &str) -> Result<Vec<RoutineFile>, String> {
    let dir = files::global_dir()?;
    let Ok(entries) = std::fs::read_dir(&dir) else { return Ok(Vec::new()) };
    let prefix = format!("{agent_id}-");
    let mut paths: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let stem = name.strip_suffix(".md")?.to_owned();
            stem.starts_with(&prefix).then_some((stem, entry.path()))
        })
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for (stem, path) in paths {
        let file = read_file(path, stem, agent_id)?;
        if file.text.trim().is_empty() {
            continue;
        }
        out.push(file);
    }
    Ok(out)
}

fn file_lines(file: &RoutineFile) -> Vec<(usize, String)> {
    let body = &file.text[file.body_start..];
    body.split('\n')
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| (index, line.to_owned()))
        .collect()
}

fn parse_body_line(line: &str) -> (String, String) {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("- ")
        && let Some((day, text)) = rest.split_once(" · ")
        && day.len() == 10
        && day.chars().all(|c| c.is_ascii_digit() || c == '-')
    {
        return (day.to_owned(), text.trim().to_owned());
    }
    (String::new(), trimmed.to_owned())
}

/// Validate one requested line (without the date prefix or door suffix).
pub fn validate_line(raw: &str) -> Result<String, String> {
    let text = py_strip(raw);
    if text.is_empty() {
        return Err("line must be a non-empty one-line request".into());
    }
    let bad = text.chars().any(|c| {
        c.is_control()
            || matches!(
                c as u32,
                0x2028 | 0x2029 | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF
            )
    });
    if bad {
        return Err("line must be one line without control characters".into());
    }
    if text.starts_with("---") || text.starts_with("<!--") || text.starts_with("<script") {
        return Err("a line cannot start frontmatter or end the list".into());
    }
    let count = text.chars().count();
    if count > MAX_LINE_CHARS {
        return Err(format!("line is {count} characters; the most is {MAX_LINE_CHARS}"));
    }
    Ok(text.to_owned())
}

fn with_door(line: &str, door: Option<&str>) -> String {
    let Some(door) = door.filter(|d| !d.trim().is_empty()) else { return line.to_owned() };
    let lower = line.to_ascii_lowercase();
    let marker = format!("({})", door.to_ascii_lowercase());
    if lower.contains(&marker) {
        return line.to_owned();
    }
    format!("{line} ({door})")
}

fn slot_name(hm: (u32, u32)) -> &'static str {
    match hm.0 {
        5..=11 => "morning",
        12..=16 => "afternoon",
        17..=21 => "evening",
        _ => "night",
    }
}

fn plan_path(agent_id: &str, routine: &str) -> Result<(String, PathBuf), String> {
    let stem = format!("{agent_id}-{routine}");
    files::check_name(&Value::String(stem.clone()))?;
    let dir = files::global_dir()?;
    Ok((stem.clone(), dir.join(format!("{stem}.md"))))
}

/// Decide which routine an add joins and what its full line will be; nothing is written yet.
pub fn plan_add(
    agent_id: &str,
    line_raw: &str,
    time: &Value,
    routine: &Value,
    door: Option<&str>,
) -> Result<AddPlan, String> {
    let base = validate_line(line_raw)?;
    let line = with_door(&base, door);
    let count = line.chars().count();
    if count > MAX_LINE_CHARS {
        return Err(format!("line is {count} characters; the most is {MAX_LINE_CHARS}"));
    }
    let wanted_time = parse_hm(time)?;
    let wanted_routine = match routine {
        Value::Null => None,
        Value::String(name) if py_strip(name).is_empty() => None,
        Value::String(name) => {
            let name = py_strip(name);
            files::check_name(&Value::String(name.to_owned()))?;
            Some(name.to_owned())
        }
        _ => return Err("routine must be a name such as evening".into()),
    };
    let existing: Vec<RoutineFile> = routines(agent_id)?.into_iter().filter(|file| file.at.is_none()).collect();
    let (routine, time) = if let Some(name) = &wanted_routine {
        if let Some(file) = existing.iter().find(|file| &file.routine == name) {
            if let (Some(want), Some(has)) = (wanted_time, file.time)
                && !fits(want, has)
            {
                return Err(format!(
                    "the {name} routine runs at {}; a new request must fit within {FIT_MINUTES} minutes of it, or use another routine",
                    hm_text(has)
                ));
            }
            (name.clone(), file.time.or(wanted_time))
        } else {
            let Some(want) = wanted_time else {
                return Err(format!(
                    "no routine named {name} exists and no time was given; propose a time, such as 19:00, and call again with time"
                ));
            };
            (name.clone(), Some(want))
        }
    } else if let Some(want) = wanted_time {
        if let Some(file) = existing
            .iter()
            .filter(|file| file.time.is_some_and(|has| fits(want, has)))
            .min_by_key(|file| file.time.map_or(i64::MAX, |has| (minutes(want) - minutes(has)).abs()))
        {
            (file.routine.clone(), file.time)
        } else {
            (slot_name(want).to_owned(), Some(want))
        }
    } else if existing.len() == 1 {
        (existing[0].routine.clone(), existing[0].time)
    } else if existing.is_empty() {
        return Err("no routine fits; propose a time, such as 19:00, and call routine add again with time".into());
    } else {
        let names: Vec<&str> = existing.iter().map(|file| file.routine.as_str()).collect();
        return Err(format!(
            "no routine fits without a time or name; choose one of {} or give a time within {FIT_MINUTES} minutes of it",
            names.join(", ")
        ));
    };
    let time = time.ok_or("the routine has no time; give a time such as 19:00")?;
    let (stem, path) = plan_path(agent_id, &routine)?;
    let create = !existing.iter().any(|file| file.routine == routine);
    let body_line = format!("- {} · {line}", today());
    Ok(AddPlan { agent_id: agent_id.to_owned(), routine, stem, path, time: hm_text(time), create, body_line, line })
}

/// A one-off reminder: `at` is `HH:MM` (its next time), `YYYY-MM-DD HH:MM`, or a duration from now such as `20m`.
pub fn plan_once(agent_id: &str, line_raw: &str, at: &Value, door: Option<&str>) -> Result<AddPlan, String> {
    if !super::service::enabled() {
        return Err("automations are off in Settings, so a reminder would never come".into());
    }
    let line = with_door(&validate_line(line_raw)?, door);
    let count = line.chars().count();
    if count > MAX_LINE_CHARS {
        return Err(format!("line is {count} characters; the most is {MAX_LINE_CHARS}"));
    }
    let moment = reminder_moment(at)?;
    let routine = format!("once-{}", nx_base::ids::token_hex(4));
    let (stem, path) = plan_path(agent_id, &routine)?;
    let body_line = format!("- {} · {line}", today());
    Ok(AddPlan { agent_id: agent_id.to_owned(), routine, stem, path, time: moment, create: true, body_line, line })
}

/// When a reminder is due, as its file says it.
fn reminder_moment(at: &Value) -> Result<String, String> {
    let help = "at must be HH:MM, YYYY-MM-DD HH:MM, or a time from now such as 20m";
    let text = at.as_str().map(py_strip).filter(|text| !text.is_empty()).ok_or(help)?;
    let now = now();
    let minute = |moment: f64| nx_base::time::local_strftime("%Y-%m-%d %H:%M", moment);
    let moment = if let Ok(seconds) = parse_duration(&Value::String(text.to_owned())) {
        now + seconds as f64
    } else if text.len() <= 5 {
        let hm = parse_hm(&Value::String(text.to_owned())).map_err(|_| help.to_owned())?.ok_or(help)?;
        let on = |day: f64| parse_moment(&Value::String(format!("{} {}", &minute(day)[..10], hm_text(hm))));
        let today = on(now)?;
        if today > now { today } else { on(now + 86400.0)? }
    } else {
        parse_moment(&Value::String(text.to_owned())).map_err(|_| help.to_owned())?
    };
    if moment <= now {
        return Err(format!("{} is already past; it is {} now", minute(moment), minute(now)));
    }
    if moment - now > 366.0 * 86400.0 {
        return Err("a reminder can be at most a year ahead".into());
    }
    let text = nx_base::time::local_strftime("%Y-%m-%d %H:%M:%S", moment);
    Ok(text.strip_suffix(":00").unwrap_or(&text).to_owned())
}

/// A reminder's time as people say it, without seconds.
pub fn spoken_time(time: &str) -> &str {
    time.get(..16).unwrap_or(time)
}

/// Move a one-off reminder to another time; what it says stays.
pub fn change_once(agent_id: &str, id: &str, at: &Value) -> Result<String, String> {
    let bad = || "id must be a reminder's id from routine list".to_owned();
    let (routine, _) = id.rsplit_once(':').ok_or_else(bad)?;
    let (stem, path) = plan_path(agent_id, routine).map_err(|_| bad())?;
    let file = read_file(path.clone(), stem.clone(), agent_id).map_err(|_| bad())?;
    let Some(old) = &file.at else {
        return Err("only a one-off reminder's time can be changed; remove a routine's line and add it again".into());
    };
    let moment = reminder_moment(at)?;
    let head = file.text[..file.body_start].replacen(old.as_str(), &moment, 1);
    let text = format!("{head}{}", &file.text[file.body_start..]);
    files::parse_text(&text, &stem, "global", None, None, &path.to_string_lossy())?;
    atomic_write(&path, &text)?;
    reset_due(&stem)?;
    let what = reminder_line(&file.text[file.body_start..]);
    Ok(format!("Reminder moved from {} to {}: {what}", spoken_time(old), spoken_time(&moment)))
}

/// What a reminder is about, without its day and door.
fn reminder_line(prompt: &str) -> String {
    let lines: Vec<String> = prompt
        .lines()
        .map(|line| parse_body_line(line).1)
        .filter(|line| !line.is_empty())
        .map(|line| line.trim_end_matches("(WhatsApp)").trim_end().to_owned())
        .collect();
    lines.join("; ")
}

/// What a due reminder is called and what it says. It says so when it comes late.
pub fn reminder_text(prompt: &str, at: f64, now: f64) -> (String, String) {
    let what = reminder_line(prompt);
    if now - at <= LATE_REMINDER_SECONDS {
        return ("Reminder".into(), what);
    }
    let clock = |format: &str, moment: f64| nx_base::time::local_strftime(format, moment);
    let same_day = clock("%Y-%m-%d", at) == clock("%Y-%m-%d", now);
    (format!("Late reminder, for {}", clock(if same_day { "%H:%M" } else { "%Y-%m-%d %H:%M" }, at)), what)
}

fn atomic_write(path: &PathBuf, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_file_name(format!(".{}.tmp", nx_base::ids::token_hex(6)));
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)).map_err(|e| e.to_string())
}

fn routine_store() -> Result<AutomationStore, String> {
    let path = AutomationStore::default_path().map_err(|e| e.to_string())?;
    AutomationStore::open(path).map_err(|e| e.to_string())
}

fn reset_due(stem: &str) -> Result<(), String> {
    routine_store()?.set_state(&format!("global:{stem}"), &[Set::NextDue(None)]).map_err(|e| e.to_string())
}

fn forget_routine_state(stem: &str) -> Result<(), String> {
    routine_store()?.forget_state(&format!("global:{stem}")).map_err(|e| e.to_string())
}

/// Write the planned line, creating the routine file when needed and keeping everything already there.
pub fn write_add(plan: &AddPlan) -> Result<(), String> {
    let path = files::global_dir()?.join(format!("{}.md", plan.stem));
    let text = if is_once(plan) {
        format!(
            "---\ndescription: One-off reminder\nat: \"{}\"\ngeneral_agent: {}\n---\n{}\n",
            plan.time, plan.agent_id, plan.body_line
        )
    } else if plan.create {
        let (h, m) = parse_hm(&Value::String(plan.time.clone()))?.ok_or("time is required")?;
        let word = plan.routine.replace(['-', '_'], " ");
        let mut chars = word.chars();
        let description = match chars.next() {
            Some(first) => format!("{}{} routine", first.to_uppercase(), chars.as_str()),
            None => "Routine".into(),
        };
        format!(
            "---\ndescription: {description}\ncron: \"{m} {h} * * *\"\ngeneral_agent: {}\n---\n{}\n",
            plan.agent_id, plan.body_line
        )
    } else {
        let existing = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let at = body_start(&existing)?;
        let mut out = existing.clone();
        if !out.ends_with('\n') && !out[at..].trim().is_empty() {
            out.push('\n');
        }
        if !out[at..].trim().is_empty() && out[at..].ends_with('\n') && out[at..].ends_with("\n\n") {
            // keep one trailing newline between lines
        }
        out.push_str(&plan.body_line);
        out.push('\n');
        out
    };
    let stem = plan.stem.clone();
    files::parse_text(&text, &stem, "global", None, None, &plan.path.to_string_lossy())?;
    atomic_write(&files::global_dir()?.join(format!("{}.md", plan.stem)), &text)?;
    reset_due(&plan.stem)?;
    Ok(())
}

/// A one-off reminder's time has a date.
pub fn is_once(plan: &AddPlan) -> bool {
    plan.time.len() > 5
}

pub fn add(plan: &AddPlan) -> Result<String, String> {
    write_add(plan)?;
    if is_once(plan) {
        return Ok(format!("Reminder set for {}: {}", spoken_time(&plan.time), plan.line));
    }
    Ok(format!("Added to the {} routine ({}): {}", plan.routine, plan.time, plan.line))
}

/// Every line of every routine of this agent, optionally only one routine's.
pub fn list(agent_id: &str, routine: Option<&str>) -> Result<Vec<RoutineLine>, String> {
    let wanted = routine.map(py_strip).filter(|r| !r.is_empty());
    let mut out = Vec::new();
    for file in routines(agent_id)? {
        if wanted.is_some_and(|name| file.routine != name) {
            continue;
        }
        let time = file.at.clone().or(file.time.map(hm_text)).unwrap_or_default();
        for (index, line) in file_lines(&file) {
            let (day, text) = parse_body_line(&line);
            out.push(RoutineLine {
                id: format!("{}:{index}", file.routine),
                routine: file.routine.clone(),
                time: time.clone(),
                day,
                text,
            });
        }
    }
    Ok(out)
}

/// Remove one line by its id; removing the last line deletes the routine file.
pub fn remove(agent_id: &str, id: &str) -> Result<RoutineLine, String> {
    let bad = || "id must be a routine line id from routine list".to_owned();
    let (routine, index) = id.rsplit_once(':').ok_or_else(bad)?;
    let index: usize = index.parse().map_err(|_| bad())?;
    if routine.is_empty() {
        return Err(bad());
    }
    files::check_name(&Value::String(format!("{agent_id}-{routine}")))?;
    let dir = files::global_dir()?;
    let stem = format!("{agent_id}-{routine}");
    let path = dir.join(format!("{stem}.md"));
    let file = read_file(path.clone(), stem.clone(), agent_id)?;
    let body = &file.text[file.body_start..];
    let lines: Vec<&str> = body.split('\n').collect();
    if index >= lines.len() || lines[index].trim().is_empty() {
        return Err("no routine line has that id".into());
    }
    let removed_line = lines[index];
    let (day, text) = parse_body_line(removed_line);
    let removed = RoutineLine {
        id: id.to_owned(),
        routine: routine.to_owned(),
        time: file.at.clone().or(file.time.map(hm_text)).unwrap_or_default(),
        day,
        text,
    };
    let kept: Vec<&str> = lines.iter().enumerate().filter(|(i, _)| *i != index).map(|(_, l)| *l).collect();
    let any_left = kept.iter().any(|l| !l.trim().is_empty());
    if !any_left {
        std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        forget_routine_state(&stem)?;
        return Ok(removed);
    }
    let prefix = &file.text[..file.body_start];
    let mut body_text = kept.join("\n");
    if body_text.ends_with('\n') {
        while body_text.ends_with("\n\n") {
            body_text.pop();
        }
    } else {
        body_text.push('\n');
    }
    while body_text.starts_with('\n') {
        body_text.remove(0);
    }
    let content = format!("{prefix}{body_text}");
    files::parse_text(&content, &file.stem, "global", None, None, &path.to_string_lossy())?;
    atomic_write(&path, &content)?;
    reset_due(&stem)?;
    Ok(removed)
}

/// Whether the routine asks to tell the user through WhatsApp (a line carries `(WhatsApp)`).
pub fn routine_uses_whatsapp(prompt: &str) -> bool {
    prompt.to_ascii_lowercase().contains("(whatsapp)")
}

/// A value for frontmatter schedule validation, exposed for tests.
pub fn schedule_of(text: &str) -> Result<Schedule, String> {
    let (meta, _) = files::split_frontmatter(text)?;
    let null = Value::Null;
    Schedule::parse(meta.get("every").unwrap_or(&null), meta.get("cron").unwrap_or(&null))
}
