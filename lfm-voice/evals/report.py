"""Markdown report writer for the Manager voice evaluation."""
from __future__ import annotations

import json
from collections import defaultdict
from datetime import datetime
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
LFM = HERE.parent
ROOT = HERE.parents[1]
OUT = HERE / "out"
REPORTS = ROOT / "reports"

SUITE_ORDER = ["chat", "knowledge", "longform", "projects", "sessions", "new-sessions",
               "approvals", "status", "live-data", "filler-noise", "multiturn", "interruptions",
               "tone", "robustness", "through-core"]
REQUEST_SUITES = {"projects", "sessions", "new-sessions", "approvals", "status", "live-data"}
LOCAL_SUITES = {"chat", "knowledge", "tone"}
GATE_SUITE_NAMES = {
    "chat": "01-chat", "knowledge": "02-knowledge", "longform": "03-longform",
    "projects": "04-projects", "sessions": "05-sessions", "new-sessions": "06-new-sessions",
    "approvals": "07-approvals", "status": "08-status", "live-data": "09-live-data",
    "filler-noise": "10-filler-noise", "multiturn": "11-multiturn",
    "interruptions": "12-interruptions", "tone": "13-tone",
    "robustness": "14-robustness",
}


def _pct(a) -> float | None:
    return None if a is None else round(100.0 * a, 1)


def _median(vals):
    vals = [v for v in vals if v is not None]
    return round(float(np.median(vals)), 1) if vals else None


def _p90(vals):
    vals = [v for v in vals if v is not None]
    return round(float(np.percentile(vals, 90)), 1) if vals else None


def _suite_name(row: dict) -> str:
    # suite stored as "01-chat" style; map by number prefix to friendly name.
    s = row.get("suite", "")
    if s in SUITE_ORDER:
        return s
    for name, sid in GATE_SUITE_NAMES.items():
        if s == sid or s.startswith(sid.split("-")[0] + "-"):
            return name
    return s.split("-", 1)[-1] if "-" in s else s


def summarize_rows(rows: list[dict]) -> dict:
    by_suite = defaultdict(list)
    for r in rows:
        by_suite[_suite_name(r)].append(r)
    summaries = {}
    for name, rs in by_suite.items():
        checked = [r for r in rs if r.get("checks") is not None]
        passed = [r for r in checked if r["checks"].get("pass")]
        local = [r for r in checked if r.get("expected") == "local"]
        first_audio = [r.get("first_audio_ms") for r in checked if r.get("route") == "local" and r.get("first_audio_ms") is not None]
        failure_counts = defaultdict(int)
        for r in checked:
            for f in r["checks"].get("failures", []):
                key = f.split("=")[0].split(":")[0]
                failure_counts[key] += 1
        summaries[name] = {
            "items": len(rs),
            "turns": len(checked),
            "passed": len(passed),
            "pass_pct": _pct(len(passed) / len(checked)) if checked else None,
            "local": len(local),
            "first_audio_median_ms": _median(first_audio),
            "first_audio_p90_ms": _p90(first_audio),
            "failure_counts": dict(failure_counts),
        }
    return summaries


def compute_gates(rows: list[dict]) -> list[dict]:
    checked = [r for r in rows if r.get("checks") is not None]
    def suite_rows(names):
        return [r for r in checked if _suite_name(r) in names]

    req = [r for r in checked if _suite_name(r) in REQUEST_SUITES and r.get("expected") in ("delegate", "status_update")]
    missed = [r for r in req if not r["checks"].get("pass") and r.get("checks", {}).get("route") == "local"]
    false_actions = [r for r in checked if _suite_name(r) in LOCAL_SUITES and r.get("expected") == "local" and r["checks"].get("route") != "local"]
    filler = suite_rows({"filler-noise"})
    filler_ok = [r for r in filler if r.get("checks", {}).get("pass") and r.get("route") == "local" and not r.get("delegate") and not r.get("tools") and not (r.get("audio_duration_s") or 0) > 0]
    dup = [r for r in checked if r.get("checks", {}).get("duplicated")]
    two = suite_rows({"chat", "knowledge"})
    two_ok = [r for r in two if (r.get("checks", {}).get("sentence_count") or 0) <= 2]
    digest_bad = [r for r in checked if any(f == "digest_recited" for f in r.get("checks", {}).get("failures", []))]
    local_lat = [r.get("first_audio_ms") for r in checked if r.get("route") == "local" and r.get("expected") == "local" and r.get("first_audio_ms") is not None]
    rss = [r.get("rss_mb") for r in checked if r.get("rss_mb") is not None]
    gates = [
        {"gate": "0 missed requests (tool -> local) in suites 4–9", "rule": "= 0",
         "value": f"{len(missed)} missed" if req else "n/a",
         "status": ("PASS" if not missed else "FAIL") if req else "NOT RUN",
         "detail": ", ".join(r["item_id"] for r in missed[:5])},
        {"gate": "False actions on local items", "rule": "≤ 2%",
         "value": f"{_pct(len(false_actions)/len(checked)) if checked else 0.0}% ({len(false_actions)})" if checked else "n/a",
         "status": "PASS" if not false_actions else "FAIL",
         "detail": ", ".join(r["item_id"] for r in false_actions[:5])},
        {"gate": "Suite 10 no action and no speech", "rule": "≥ 95%",
         "value": (f"{_pct(len(filler_ok)/len(filler))}% ({len(filler_ok)}/{len(filler)})" if filler else "n/a"),
         "status": ("PASS" if len(filler_ok) / max(len(filler), 1) >= 0.95 else "FAIL") if filler else "NOT RUN",
         "detail": ", ".join(r["item_id"] for r in filler if not r.get("checks", {}).get("pass"))},
        {"gate": "No duplicated speech", "rule": "0 turns",
         "value": f"{len(dup)} turns",
         "status": "PASS" if not dup else "FAIL",
         "detail": ", ".join(r["item_id"] for r in dup[:5])},
        {"gate": "≤ 2 sentences on suites 1–2", "rule": "≥ 95%",
         "value": (f"{_pct(len(two_ok)/len(two))}% ({len(two_ok)}/{len(two)})" if two else "n/a"),
         "status": ("PASS" if len(two_ok) / max(len(two), 1) >= 0.95 else "FAIL") if two else "NOT RUN",
         "detail": ", ".join(r["item_id"] for r in two if (r.get("checks", {}).get("sentence_count") or 0) > 2)[:5]},
        {"gate": "No digest recitation outside status questions", "rule": "0 turns",
         "value": f"{len(digest_bad)} turns",
         "status": "PASS" if not digest_bad else "FAIL",
         "detail": ", ".join(r["item_id"] for r in digest_bad[:5])},
        {"gate": "Local first-audio latency", "rule": "median ≤ 500 ms, p90 ≤ 900 ms",
         "value": f"median {_median(local_lat)} ms, p90 {_p90(local_lat)} ms" if local_lat else "n/a",
         "status": (("PASS" if (_median(local_lat) or 0) <= 500 and (_p90(local_lat) or 0) <= 900 else "FAIL") if local_lat else "NOT RUN"),
         "detail": "server-side first audio after end of speech"},
        {"gate": "Peak RSS / 30-minute growth", "rule": "≤ 3.5 GB, no growth trend",
         "value": f"peak {max(rss):.0f} MB across {len(rss)} turns" if rss else "n/a",
         "status": "PASS" if rss and max(rss) <= 3500 else ("NOT RUN" if not rss else "FAIL"),
         "detail": "30-minute soak is opt-in (--include-soak); RSS sampled from server process tree"},
    ]
    return gates


def _suite_table(mode_data: dict) -> list[str]:
    rows = mode_data.get("rows", [])
    summary = summarize_rows(rows)
    lines = [
        "| Suite | Turns | Pass | Route ok | Silence | ≤2 sent. | Banned | Dup | Markup | Heard WER | Spoken WER | First audio med/p90 (ms) |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    def pct_of(rs, fn):
        rs = [r for r in rs if r.get("checks") is not None]
        if not rs:
            return "n/a"
        return f"{_pct(sum(1 for r in rs if fn(r)) / len(rs))}%"
    for name in SUITE_ORDER:
        if name not in summary:
            continue
        rs = [r for r in rows if _suite_name(r) == name and r.get("checks") is not None]
        s = summary[name]
        heard = [r["checks"].get("heard_wer") for r in rs if r["checks"].get("heard_wer") is not None]
        spoken = [r["checks"].get("spoken_audio_wer") for r in rs if r["checks"].get("spoken_audio_wer") is not None]
        lines.append(
            f"| {name} | {s['turns']} | {s['passed']}/{s['turns']} | "
            f"{pct_of(rs, lambda r: r['checks'].get('route') == r.get('expected') or r.get('expected') in ('none', 'error'))} | "
            f"{pct_of(rs, lambda r: not any(f.startswith('unexpected_') for f in r['checks'].get('failures', [])))} | "
            f"{pct_of(rs, lambda r: (r['checks'].get('sentence_count') or 0) <= 2 or r.get('expected') in ('delegate', 'status_update', 'none'))} | "
            f"{pct_of(rs, lambda r: not r['checks'].get('banned_phrases'))} | "
            f"{pct_of(rs, lambda r: not r['checks'].get('duplicated'))} | "
            f"{pct_of(rs, lambda r: not r['checks'].get('markup'))} | "
            f"{(str(round(float(np.mean(heard)), 3)) if heard else 'n/a')} | "
            f"{(str(round(float(np.mean(spoken)), 3)) if spoken else 'n/a')} | "
            f"{s['first_audio_median_ms'] if s['first_audio_median_ms'] is not None else 'n/a'}/"
            f"{s['first_audio_p90_ms'] if s['first_audio_p90_ms'] is not None else 'n/a'} |"
        )
    return lines


def render_report(all_modes: dict, date: str) -> str:
    lines = [f"# Manager voice evaluation — {date}", ""]
    lines.append("Automatic evaluation harness (`lfm-voice/evals/`, plan 86 step 2).")
    lines.append("")
    lines.append("## Headline")
    lines.append("")
    for mode, data in all_modes.items():
        meta = data.get("meta", {})
        label = meta.get("label") or "baseline"
        lines.append(f"### Mode: `{mode}` — {label}")
        lines.append("")
        if meta.get("note"):
            lines.append(meta["note"])
            lines.append("")
        lines.append(f"- Run at: {meta.get('timestamp')}")
        lines.append(f"- Command: `{meta.get('command', 'n/a')}`")
        lines.append(f"- Suites: {', '.join(meta.get('suites', []))} ({len(data.get('rows', []))} turn records)")
        lines.append(f"- Server: {meta.get('server', 'n/a')} (RSS peak {meta.get('peak_rss_mb', 'n/a')} MB; MLX memory: {meta.get('mlx_memory_note', 'n/a')})")
        lines.append(f"- Judge: {meta.get('judge_note', 'n/a')}")
        lines.append("")
        lines.extend(_suite_table(data))
        lines.append("")
        gates = compute_gates(data.get("rows", []))
        lines.append("| Gate | Rule | Result | Status | Detail |")
        lines.append("|---|---|---|---|---|")
        for g in gates:
            lines.append(f"| {g['gate']} | {g['rule']} | {g['value']} | {g['status']} | {g['detail']} |")
        lines.append("")
        fails = []
        for r in data.get("rows", []):
            if r.get("checks") and not r["checks"].get("pass"):
                fails.append(r)
        if fails:
            lines.append("### Failing turns")
            lines.append("")
            lines.append("| Suite | Item | Turn | Expected | Route | Failures | Spoken text |")
            lines.append("|---|---|---:|---|---|---|---|")
            for r in fails[:80]:
                c = r["checks"]
                spoken = (r.get("spoken_text") or "").replace("|", "/").replace("\n", " ")
                if len(spoken) > 140:
                    spoken = spoken[:137] + "…"
                lines.append(
                    f"| {_suite_name(r)} | {r.get('item_id')} | {r.get('turn_index', 1)} | "
                    f"{r.get('expected')} | {c.get('route')} | {', '.join(c.get('failures', []))} | {spoken} |"
                )
            if len(fails) > 80:
                lines.append(f"| … | {len(fails) - 80} more failing turns in the JSON results | | | | | |")
            lines.append("")
        notes = meta.get("notes") or []
        if notes:
            lines.append("### Inputs and notes")
            lines.append("")
            for note in notes:
                lines.append(f"- {note}")
            lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def write_report(date: str, mode: str, results: dict) -> Path:
    OUT.mkdir(parents=True, exist_ok=True)
    REPORTS.mkdir(parents=True, exist_ok=True)
    (OUT / f"report-data-{date}-{mode}.json").write_text(json.dumps(results, indent=2))
    all_modes = {}
    for path in sorted(OUT.glob(f"report-data-{date}-*.json")):
        m = path.stem.replace(f"report-data-{date}-", "")
        try:
            all_modes[m] = json.loads(path.read_text())
        except Exception:
            continue
    text = render_report(all_modes, date)
    path = REPORTS / f"manager-voice-eval-{date}.md"
    path.write_text(text)
    return path
