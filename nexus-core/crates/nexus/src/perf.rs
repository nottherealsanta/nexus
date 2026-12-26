//! The `nexus perf` report (`perf.py`): Core's routes, stalls and slow requests, then the TUI's own timings.

use std::path::Path;

use serde_json::Value;

/// The newest lines of a client's perf log (`tui-perf.jsonl`), oldest first.
pub fn read_client_log(path: &Path, limit: usize) -> Vec<Value> {
    let Ok(raw) = std::fs::read(path) else { return Vec::new() };
    let text = String::from_utf8_lossy(&raw);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(limit)..].iter().filter_map(|line| serde_json::from_str(line).ok()).collect()
}

/// A value as Python's `str` prints it in these reports; `-` when absent.
fn show(value: &Value) -> String {
    match value {
        Value::Null => "-".into(),
        Value::String(text) => text.clone(),
        Value::Number(number) if number.is_f64() => nx_base::json::py_float_repr(number.as_f64().unwrap_or(0.0)),
        other => other.to_string(),
    }
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn newest(rows: &[Value], top: usize) -> &[Value] {
    &rows[rows.len().saturating_sub(top)..]
}

fn clipped(value: &Value, width: usize) -> String {
    show(value).chars().take(width).collect()
}

fn clock(value: &Value) -> String {
    let seconds = value.as_f64().unwrap_or(0.0) as libc::time_t;
    // SAFETY: `localtime_r` fills the zeroed `tm`; both pointers are to locals.
    let local = unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut local);
        local
    };
    format!("{:02}:{:02}:{:02}", local.tm_hour, local.tm_min, local.tm_sec)
}

fn core_report(out: &mut Vec<String>, core: &Value, top: usize) {
    let (lag, late) = (&core["loop"], &core["loop"]["late"]);
    out.push(format!(
        "Core pid {} · cpu {}% · loop late max {} ms (≥100ms {}, ≥250ms {}, ≥1s {}) · tasks {}",
        show(&core["pid"]),
        show(&core["cpu_percent"]),
        show(&lag["max_late_ms"]),
        show(&late["100ms"]),
        show(&late["250ms"]),
        show(&late["1s"]),
        show(&lag["tasks"])
    ));
    out.push(String::new());
    out.push(format!("{:<34} {:>6} {:>8} {:>8} {:>8} {:>9}", "route", "count", "p50 ms", "p95 ms", "max ms", "bytes"));
    for r in rows(&core["routes"]).iter().take(top) {
        out.push(format!(
            "{:<34} {:>6} {:>8} {:>8} {:>8} {:>9}",
            clipped(&r["route"], 34),
            show(&r["count"]),
            show(&r["p50_ms"]),
            show(&r["p95_ms"]),
            show(&r["max_ms"]),
            show(&r["mean_bytes"])
        ));
    }
    if !rows(&core["stalls"]).is_empty() {
        out.push(String::new());
        out.push("Event-loop stalls (newest last):".into());
        for s in newest(rows(&core["stalls"]), top) {
            let open: Vec<String> = rows(&s["inflight"])
                .iter()
                .map(|i| format!("{} ({} ms)", show(&i["route"]), show(&i["open_ms"])))
                .collect();
            let names = if open.is_empty() { "background work".into() } else { open.join(", ") };
            out.push(format!("  {}  {:>7} ms late · {names}", clock(&s["at"]), show(&s["late_ms"])));
        }
    }
    if !rows(&core["slow"]).is_empty() {
        out.push(String::new());
        out.push(format!("Slow Core requests ≥{:.0} ms (newest last):", core["slow_ms"].as_f64().unwrap_or(0.0)));
        for s in newest(rows(&core["slow"]), top) {
            out.push(format!(
                "  {}  {:<30} {:>8} ms  cpu {:>7} ms  {:>9} B  {}",
                clock(&s["at"]),
                show(&s["route"]),
                show(&s["ms"]),
                show(&s["cpu_ms"]),
                show(&s["bytes"]),
                s["trace"].as_str().unwrap_or("")
            ));
        }
    }
    if !rows(&core["slow_turn_starts"]).is_empty() {
        let limit = core["turn_start_slow_ms"].as_f64().unwrap_or(500.0);
        out.push(String::new());
        out.push(format!("Slow turn starts ≥{limit:.0} ms (newest last):"));
        for s in newest(rows(&core["slow_turn_starts"]), top) {
            let phases: Vec<String> = s["phases"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, value)| format!("{name} {:.1} ms", value.as_f64().unwrap_or(0.0)))
                .collect();
            let (at, total) = (clock(&s["at"]), show(&s["total_ms"]));
            out.push(format!("  {at}  {total:>8} ms  {}  {}", show(&s["turn_id"]), phases.join(", ")));
        }
    }
}

pub fn render(core: Option<&Value>, client: &[Value], top: usize) -> String {
    let mut out = Vec::new();
    match core {
        None => out.push("Core: daemon not running".to_owned()),
        Some(core) => core_report(&mut out, core, top),
    }
    let of = |kind: &str| -> Vec<Value> { client.iter().filter(|e| e["kind"] == kind).cloned().collect() };
    let (loads, slow) = (of("history"), of("request"));
    out.push(String::new());
    if client.is_empty() {
        out.push("TUI: no timings yet (written to logs/tui-perf.jsonl)".into());
        return out.join("\n");
    }
    if !loads.is_empty() {
        out.push(
            "TUI session opens (newest last): one /open request; older loads: first parallel requests + older turn pages"
                .into(),
        );
        for e in newest(&loads, top) {
            let ph = &e["phases"];
            let or = |key: &str, absent: &str| ph.get(key).map_or_else(|| absent.to_owned(), show);
            let phases = if ph.get("open_ms").is_some() {
                format!("open {} ms · {} request · ", or("open_ms", "-"), or("requests", "1"))
            } else {
                let (first, pages, older) = (or("first_ms", "-"), or("older_pages", "0"), or("older_ms", "-"));
                format!("first {first} ms · {pages} older pages {older} ms · ")
            };
            let error =
                e["error"].as_str().filter(|e| !e.is_empty()).map(|e| format!("  ERROR {e}")).unwrap_or_default();
            out.push(format!(
                "  {}  {:>8} ms  {phases}{} messages, {} turns  {}{error}",
                clock(&e["at"]),
                show(&e["ms"]),
                show(&e["messages"]),
                show(&e["turns"]),
                show(&e["session"])
            ));
        }
    }
    if !slow.is_empty() {
        out.push(String::new());
        out.push("TUI slow requests (newest last): outside Core = queued in Core's loop, network, body read".into());
        for e in newest(&slow, top) {
            out.push(format!(
                "  {}  {:<6} {:<40} {:>8} ms  core {:>8}  outside {:>8}  {:>9} B",
                clock(&e["at"]),
                show(&e["method"]),
                clipped(&e["route"], 40),
                show(&e["ms"]),
                show(&e["core_ms"]),
                show(&e["outside_core_ms"]),
                show(&e["bytes"])
            ));
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_report_names_routes_stalls_slow_turns_and_the_tui() {
        let core = json!({"pid": 7, "cpu_percent": 3.5, "slow_ms": 250.0, "turn_start_slow_ms": 500.0,
            "loop": {"max_late_ms": 120.0, "late": {"100ms": 1, "250ms": 0, "1s": 0}, "tasks": 9},
            "routes": [{"route": "GET /api/session", "count": 2, "p50_ms": 1.0, "p95_ms": 2.5, "max_ms": 2.5, "mean_bytes": 40}],
            "stalls": [{"at": 0, "late_ms": 120.0, "inflight": []}],
            "slow": [{"at": 0, "route": "GET /x", "ms": 300.0, "cpu_ms": 1.0, "bytes": null, "trace": null}],
            "slow_turn_starts": [{"at": 0, "turn_id": "trn_1", "total_ms": 600.0, "phases": {"hooks": 550.0, "other": 50.0}}]});
        let tui = [
            json!({"kind": "history", "at": 0, "ms": 12, "phases": {"open_ms": 10}, "messages": 3, "turns": 1, "session": "s"}),
            json!({"kind": "request", "at": 0, "method": "GET", "route": "/r", "ms": 400, "core_ms": null}),
        ];
        let text = render(Some(&core), &tui, 12);
        for wanted in [
            "Core pid 7 · cpu 3.5% · loop late max 120.0 ms (≥100ms 1, ≥250ms 0, ≥1s 0) · tasks 9",
            "GET /api/session                        2      1.0      2.5      2.5        40",
            "120.0 ms late · background work",
            "Slow Core requests ≥250 ms",
            "hooks 550.0 ms, other 50.0 ms",
            "open 10 ms · 1 request · 3 messages, 1 turns  s",
            "GET    /r",
        ] {
            assert!(text.contains(wanted), "{wanted}\n---\n{text}");
        }
        let empty = render(None, &[], 12);
        assert_eq!(empty, "Core: daemon not running\n\nTUI: no timings yet (written to logs/tui-perf.jsonl)");
    }

    #[test]
    fn a_log_keeps_its_newest_readable_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        std::fs::write(&path, "{\"n\":1}\nbroken\n{\"n\":2}\n{\"n\":3}\n").unwrap();
        assert_eq!(read_client_log(&path, 3), [json!({"n": 2}), json!({"n": 3})]);
        assert!(read_client_log(&dir.path().join("none"), 3).is_empty());
    }
}
