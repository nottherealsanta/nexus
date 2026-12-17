"""Render the clean final T-vs-A2 report (plan 86 Decision rule)."""
from __future__ import annotations

import json
from collections import defaultdict
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = HERE / "out"
REPORTS = ROOT / "reports"
DATE = "2026-12-18"
FILES = {
    "text": (OUT / f"final-results-{DATE}-text-main.json",
             OUT / f"final-results-{DATE}-text-core.json"),
    "audio2": (OUT / f"final-results-{DATE}-audio2-main.json",
               OUT / f"final-results-{DATE}-audio2-core.json"),
}
PREV_DATE = "2026-12-17"
PREV_REPORT = REPORTS / f"manager-voice-eval-{PREV_DATE}-final.md"
SUITES = [
    ("01-chat", "1 chat"), ("02-knowledge", "2 knowledge"), ("03-longform", "3 long-form"),
    ("04-projects", "4 projects"), ("05-sessions", "5 sessions"),
    ("06-new-sessions", "6 new sessions"), ("07-approvals", "7 approvals"),
    ("08-status", "8 status"), ("09-live-data", "9 live data"),
    ("10-filler-noise", "10 filler/noise"), ("11-multiturn", "11 multi-turn"),
    ("12-interruptions", "12 interruptions"), ("13-tone", "13 tone"),
    ("14-robustness", "14 robustness"), ("15-through-core", "15 through Core"),
]


def load(mode):
    main_p, core_p = FILES[mode]
    main = json.loads(main_p.read_text()) if main_p.exists() else {"rows": [], "meta": {}}
    core = json.loads(core_p.read_text()) if core_p.exists() else {"rows": [], "meta": {}}
    alt_p = OUT / f"final-results-{DATE}-{mode}-interruptions.json"
    if alt_p.exists():
        alt = json.loads(alt_p.read_text())
        main = {**main, "rows": [r for r in main.get("rows", []) if not str(r.get("suite", "")).startswith("12-")]
                + [r for r in alt.get("rows", []) if str(r.get("suite", "")).startswith("12-")]}
    return main, core


def suite_key(row):
    s = row.get("suite", "")
    for sid, _ in SUITES:
        if s == sid or s.startswith(sid.split("-")[0] + "-"):
            return sid
    return s


def load_prev_gates():
    """Gate value/status pairs from the 2026-12-17 Phonon final report."""
    if not PREV_REPORT.exists():
        return {}
    out = {}
    for line in PREV_REPORT.read_text().splitlines():
        if not line.startswith("| ") or line.startswith("|---") or "Hard gate" in line:
            continue
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) != 6:
            continue
        gate, rule, t_val, t_st, a_val, a_st = cells
        out[gate] = {"t": f"{t_val} ({t_st})", "a2": f"{a_val} ({a_st})",
                     "t_pass": t_st == "PASS", "a2_pass": a_st == "PASS"}
    return out


def load_prev_suites():
    """(suite label, mode) -> (pass, route ok) from the 2026-12-17 report table."""
    if not PREV_REPORT.exists():
        return {}
    out = {}
    for line in PREV_REPORT.read_text().splitlines():
        if not line.startswith("| ") or line.startswith("|---"):
            continue
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) == 11 and cells[1] in ("text", "audio2"):
            out[(cells[0], cells[1])] = (cells[3], cells[4])
    return out


def checked(rows):
    return [r for r in rows if r.get("checks") is not None]


def med(vals):
    vals = [v for v in vals if v is not None]
    return round(float(np.median(vals)), 1) if vals else None


def p90(vals):
    vals = [v for v in vals if v is not None]
    return round(float(np.percentile(vals, 90)), 1) if vals else None


def route_ok(r):
    exp = r.get("expected")
    route = (r.get("checks") or {}).get("route")
    if exp in ("none", "error"):
        return route == "local"
    return route == exp


def analyze(mode):
    main, core = load(mode)
    rows = main.get("rows", [])
    crows = core.get("rows", [])
    cr = checked(rows)
    ccr = checked(crows)
    all_checked = cr + ccr
    facts = {"main": main, "core": core}

    # Per-suite summary
    per_suite = {}
    for sid, label in SUITES:
        rs = [r for r in cr if suite_key(r) == sid]
        if sid == "15-through-core":
            rs = [r for r in ccr if suite_key(r) == sid]
        if not rs:
            continue
        lat = [r.get("first_audio_ms") for r in rs
               if (r.get("checks") or {}).get("route") == "local" and r.get("first_audio_ms") is not None]
        heard = [r["checks"].get("heard_wer") for r in rs if r["checks"].get("heard_wer") is not None]
        spoken = [r["checks"].get("spoken_audio_wer") for r in rs if r["checks"].get("spoken_audio_wer") is not None]
        per_suite[sid] = {
            "label": label, "turns": len(rs),
            "passed": sum(1 for r in rs if r["checks"].get("pass")),
            "route_ok": sum(1 for r in rs if route_ok(r)),
            "duplicated": sum(1 for r in rs
                              if any(("duplicated_speech" in f or "side_answer_duplicated" in f
                                      or "resume_duplicated" in f) for f in r["checks"].get("failures", []))
                              or bool(r["checks"].get("repeated_sentences"))),
            "sentence_le2": sum(1 for r in rs if (r["checks"].get("sentence_count") or 0) <= 2),
            "first_median": med(lat), "first_p90": p90(lat),
            "first_n": len(lat),
            "heard_wer": round(float(np.mean(heard)), 3) if heard else None,
            "spoken_wer": round(float(np.mean(spoken)), 3) if spoken else None,
            "peak_rss": max((r.get("rss_mb") or 0) for r in rs) or None,
            "failures": sum(1 for r in rs if not r["checks"].get("pass")),
        }
    facts["per_suite"] = per_suite

    # Gates
    gates = []
    req_suites = {"04-projects", "05-sessions", "06-new-sessions", "07-approvals",
                  "08-status", "09-live-data"}
    req = [r for r in cr if suite_key(r) in req_suites and r.get("expected") in ("delegate", "status_update")]
    missed = [r for r in req if (r["checks"].get("route") == "local")]
    gates.append({
        "gate": "0 missed requests (tool → local) in suites 4–9", "rule": "= 0",
        "value": f"{len(missed)} of {len(req)} tool requests missed"
                 + (f" ({', '.join(r['item_id'] for r in missed[:6])})" if missed else ""),
        "pass": len(missed) == 0,
    })

    local_rows = [r for r in cr if r.get("expected") == "local"]
    false_actions = [r for r in local_rows if r["checks"].get("route") != "local"]
    fa_pct = round(100.0 * len(false_actions) / len(local_rows), 2) if local_rows else 0.0
    gates.append({
        "gate": "False actions on local items", "rule": "≤ 2% of local items",
        "value": f"{len(false_actions)}/{len(local_rows)} = {fa_pct}%"
                 + (f" ({', '.join(r['item_id'] for r in false_actions[:8])})" if false_actions else ""),
        "pass": fa_pct <= 2.0,
    })

    filler = [r for r in cr if suite_key(r) == "10-filler-noise"]
    filler_ok = [r for r in filler
                 if r["checks"].get("route") == "local"
                 and not r.get("tools") and not r.get("delegate_heard")
                 and not (r.get("audio_duration_s") or 0) > 0]
    fp = round(100.0 * len(filler_ok) / len(filler), 1) if filler else 0.0
    gates.append({
        "gate": "No action and no speech on suite 10", "rule": "≥ 95%",
        "value": f"{len(filler_ok)}/{len(filler)} = {fp}%"
                 + (f" (bad: {', '.join(r['item_id'] for r in filler if r not in filler_ok)})"
                    if len(filler_ok) != len(filler) else ""),
        "pass": fp >= 95.0,
    })

    dup_rows = [r for r in all_checked
                if any(("duplicated_speech" in f or "side_answer_duplicated" in f or "resume_duplicated" in f)
                       for f in r["checks"].get("failures", []))
                or bool(r["checks"].get("repeated_sentences"))]
    raw_ngram = [r for r in all_checked if r["checks"].get("duplicated") and r not in dup_rows]
    gates.append({
        "gate": "No duplicated speech", "rule": "0 turns",
        "value": f"{len(dup_rows)} duplicated-speech turns"
                 + (f" ({', '.join(r['item_id'] for r in dup_rows[:8])})" if dup_rows else "")
                 + (f"; {len(raw_ngram)} other repeated n-gram matches (I7 late intro, status digest, continuation overlap)"
                    if raw_ngram else ""),
        "pass": len(dup_rows) == 0,
    })

    two = [r for r in cr if suite_key(r) in ("01-chat", "02-knowledge")]
    two_ok = [r for r in two if (r["checks"].get("sentence_count") or 0) <= 2]
    tp = round(100.0 * len(two_ok) / len(two), 1) if two else 0.0
    gates.append({
        "gate": "≤ 2 sentences on suites 1–2", "rule": "≥ 95%",
        "value": f"{len(two_ok)}/{len(two)} = {tp}%"
                 + (f" (over: {', '.join(r['item_id'] for r in two if r not in two_ok)})"
                    if len(two_ok) != len(two) else ""),
        "pass": tp >= 95.0,
    })

    digest_bad = [r for r in cr if any(f.startswith("digest_recited") for f in r["checks"].get("failures", []))]
    gates.append({
        "gate": "No digest recitation outside status questions", "rule": "0 turns",
        "value": f"{len(digest_bad)} turns"
                 + (f" ({', '.join(r['item_id'] for r in digest_bad[:8])})" if digest_bad else ""),
        "pass": len(digest_bad) == 0,
    })

    irq_rows = [r for r in cr if suite_key(r) == "12-interruptions"]
    kind_stats = {}
    for k in ["I1", "I2", "I3", "I4", "I5", "I6", "I7", "I8", "I9", "I10"]:
        krows = [r for r in irq_rows if r.get("kind") == k]
        by_item = defaultdict(list)
        for r in krows:
            by_item[r["item_id"]].append(r)
        ok_items = sum(1 for rs in by_item.values() if all(r["checks"].get("pass") for r in rs))
        total = len(by_item)
        kind_stats[k] = {"ok": ok_items, "total": total,
                         "pct": round(100.0 * ok_items / total, 1) if total else None,
                         "rows": len(krows)}
    for k in ["I1", "I2", "I3", "I4", "I5", "I6", "I7", "I8"]:
        s = kind_stats[k]
        gates.append({
            "gate": f"Interruption {k} correct handling", "rule": "≥ 90%",
            "value": f"{s['ok']}/{s['total']} = {s['pct']}%" if s["total"] else "n/a",
            "pass": (s["pct"] is not None and s["pct"] >= 90.0),
        })

    i2_rows = [r for r in irq_rows if r.get("kind") == "I2"]
    cont_ok, cont_total, judge_scores = 0, 0, []
    for r in i2_rows:
        m = r.get("interruption_metrics") or {}
        judged = (r["checks"].get("judged") or {}).get("resume")
        auto = (not m.get("repeated_heard_sentences") and not m.get("restarted")
                and (m.get("continuity_overlap") is None or (m.get("continuity_overlap") or 0) >= 0.5))
        if judged:
            ok = int(judged.get("continues", 0)) >= 4 and int(judged.get("no_restart", 0)) >= 4
            judge_scores.append(judged)
            cont_ok += int(ok)
            cont_total += 1
        else:
            cont_ok += int(auto)
            cont_total += 1
    cp = round(100.0 * cont_ok / cont_total, 1) if cont_total else 0.0
    gates.append({
        "gate": "I2 resume continuity", "rule": "≥ 85%",
        "value": f"{cont_ok}/{cont_total} = {cp}% (judged continues≥4 and no_restart≥4)",
        "pass": cp >= 85.0,
    })
    facts["i2_judge"] = {
        "continues": round(float(np.mean([j.get("continues", 0) for j in judge_scores])), 2) if judge_scores else None,
        "no_restart": round(float(np.mean([j.get("no_restart", 0) for j in judge_scores])), 2) if judge_scores else None,
        "natural": round(float(np.mean([j.get("natural", 0) for j in judge_scores])), 2) if judge_scores else None,
        "n": len(judge_scores),
    }

    old_vals, offsets, frames_after = [], [], []
    for r in irq_rows + [r for r in ccr if r.get("kind") in ("I1", "I2", "I3", "I4", "I8")]:
        m = r.get("interruption_metrics") or {}
        for key in ("old_audio_after_barge_ms", "old_audio_after_cancel_ms"):
            if m.get(key) is not None:
                old_vals.append(float(m[key]))
        if m.get("old_audio_last_frame_offset_ms") is not None:
            offsets.append(float(m["old_audio_last_frame_offset_ms"]))
        if m.get("old_audio_frames_after_decision") is not None:
            frames_after.append(int(m["old_audio_frames_after_decision"]))
    old_max = max(old_vals) if old_vals else None
    gates.append({
        "gate": "Old audio stops after barge/cancel decision", "rule": "≤ 150 ms",
        "value": (f"max {old_max:.1f} ms over {len(old_vals)} cuts; frames after decision="
                  f"{sum(frames_after)} (max {max(frames_after) if frames_after else 0}); "
                  f"last-frame offset {min(offsets) if offsets else 'n/a'}…{max(offsets) if offsets else 'n/a'} ms")
                 if old_max is not None else "no measured cuts",
        "pass": old_max is not None and old_max <= 150.0,
    })

    bn = [r for r in irq_rows if r.get("kind") in ("I5", "I6")]
    false_stops = [r for r in bn
                   if (r.get("interruption_metrics") or {}).get("false_stop_barge")
                   or "false_stop" in r["checks"].get("failures", [])]
    bp = round(100.0 * len(false_stops) / len(bn), 1) if bn else 0.0
    gates.append({
        "gate": "Backchannel/noise false-stop", "rule": "≤ 10%",
        "value": f"{len(false_stops)}/{len(bn)} = {bp}%",
        "pass": bp <= 10.0,
    })
    verbatim_ok = sum(1 for r in bn if "not_verbatim_resume" not in r["checks"].get("failures", []))
    facts["backchannel"] = {"verbatim_ok": verbatim_ok, "total": len(bn)}

    local_lat = [r.get("first_audio_ms") for r in cr
                 if r["checks"].get("route") == "local" and r.get("expected") == "local"
                 and r.get("first_audio_ms") is not None]
    lm, lp = med(local_lat), p90(local_lat)
    gates.append({
        "gate": "Local reply first audio (server side)", "rule": "median ≤ 500 ms, p90 ≤ 900 ms",
        "value": f"median {lm} ms, p90 {lp} ms (n={len(local_lat)})",
        "pass": lm is not None and lm <= 500 and lp is not None and lp <= 900,
    })

    resume_vals, forced_vals, i8_vals = [], [], []
    for r in irq_rows + ccr:
        m = r.get("interruption_metrics") or {}
        if m.get("resume_latency_ms") is not None:
            resume_vals.append(float(m["resume_latency_ms"]))
        if m.get("forced_cut_first_audio_ms") is not None:
            forced_vals.append(float(m["forced_cut_first_audio_ms"]))
        if r.get("kind") == "I8" and r.get("first_audio_ms") is not None:
            i8_vals.append(float(r["first_audio_ms"]))
    rmax = max(resume_vals) if resume_vals else None
    fmax = max(forced_vals) if forced_vals else None
    gates.append({
        "gate": "Resume latency", "rule": "≤ 700 ms",
        "value": (f"side-answer resume silence max {rmax} ms (n={len(resume_vals)}); "
                  f"forced backchannel/noise resume max {fmax} ms (n={len(forced_vals)}); "
                  f"I8 resume-request first audio max {max(i8_vals) if i8_vals else 'n/a'} ms")
                 if rmax is not None else "no measured resumes",
        "pass": ((rmax is None or rmax <= 700) and (fmax is None or fmax <= 700)),
    })

    soak_rows = [r for r in cr if r.get("item_id") == "rob-soak-30min"]
    soak = soak_rows[0] if soak_rows else {}
    soak_peak = soak.get("rss_mb")
    soak_growth = soak.get("rss_growth_mb")
    overall_peak = (main.get("meta") or {}).get("peak_rss_mb")
    growth_ok = soak_growth is not None and soak_growth <= 200.0
    rss_ok = (soak_peak is not None and float(soak_peak) <= 3500.0 and growth_ok
              and (overall_peak is None or float(overall_peak) <= 3500.0))
    gates.append({
        "gate": "Peak RSS and 30-minute growth", "rule": "≤ 3.5 GB, no growth trend",
        "value": (f"soak peak {soak_peak} MB, growth {soak_growth} MB over {soak.get('soak_turns')} turns "
                  f"({soak.get('soak_duration_s')} s), soak latency first/last "
                  f"{soak.get('latency_first_ms')}/{soak.get('latency_last_ms')} ms; "
                  f"overall run peak {overall_peak} MB")
                 if soak else f"overall run peak {overall_peak} MB (no soak row)",
        "pass": rss_ok,
    })

    facts["gates"] = gates
    facts["kind_stats"] = kind_stats
    facts["soak"] = soak
    facts["overall_peak"] = overall_peak
    facts["local_lat"] = {"median": lm, "p90": lp, "n": len(local_lat)}
    facts["entries_checked"] = len(cr)
    facts["core_checked"] = len(ccr)
    return facts


def render(data):
    lines = [f"# Manager voice final evaluation — {DATE} (T vs A2)", ""]
    lines += [
        "Clean run of plan 86's evaluation with `--input user --synth libra`. Every non-noise speech",
        "input is either one of the user's own recordings in `lfm-voice/evals/user_wavs/` (10 chat items)",
        "or pre-generated Libra-TTS (MLX, 16 kHz mono) speech from `lfm-voice/evals/out/libra/`; no Phonon",
        "synthesis was used. Suite 13 tones map to the closest Libra styles (excited→excited, sad→sad,",
        "annoyed→serious, sarcastic→wry); other items use neutral style and normal pace. Synthetic noise",
        "(cough, laugh, door, keyboard, noise bursts, silence) and 10 dB/0 dB SNR mixes remain synthetic and",
        "are applied on top of the Libra speech. The real-Luna suite 16 was skipped (already run); suite 15",
        "ran through a scratch Core with the scripted Manager.",
        "",
        "T = `--mode text`; A2 = `--mode audio2`. Suites 1–14 ran with `--barge trelis --judge claude-cli",
        "--include-soak`; suite 12 interruption items were scored by `claude-cli`. Both modes ran alone",
        "on the GPU (latency and memory numbers are from this run). The right-hand gate columns repeat the",
        f"{PREV_DATE} Phonon-input clean run for side-by-side comparison.",
        "",
        "## Per-suite results",
        "",
        "| Suite | Mode | Turns | Pass | Route ok | ≤2 sent. | Dup | Heard WER | Spoken WER | First audio med/p90 (ms) | Peak RSS (MB) |",
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for sid, label in SUITES:
        for mode in ("text", "audio2"):
            s = data[mode]["per_suite"].get(sid)
            if not s:
                continue
            lines.append(
                f"| {label} | {mode} | {s['turns']} | {s['passed']}/{s['turns']} | "
                f"{s['route_ok']}/{s['turns']} | {s['sentence_le2']}/{s['turns']} | {s['duplicated']} | "
                f"{s['heard_wer'] if s['heard_wer'] is not None else 'n/a'} | "
                f"{s['spoken_wer'] if s['spoken_wer'] is not None else 'n/a'} | "
                f"{s['first_median'] if s['first_median'] is not None else 'n/a'}/"
                f"{s['first_p90'] if s['first_p90'] is not None else 'n/a'} (n={s['first_n']}) | "
                f"{s['peak_rss'] if s['peak_rss'] is not None else 'n/a'} |")
    lines += ["", "## Input sources", ""]
    lines += [
        "| Run | Mode | Unique inputs (user / libra / phonon / noise / recorded) | Rows (user / libra / phonon / noise / recorded) |",
        "|---|---|---|---|",
    ]
    for mode in ("text", "audio2"):
        for run_name, label in (("main", "suites 1–14"), ("core", "suite 15 through Core")):
            meta = data[mode][run_name].get("meta", {})
            uc = meta.get("input_source_counts", {})
            rc = meta.get("input_source_row_counts", {})
            u_txt = " / ".join(f"{k}={uc.get(k, 0)}" for k in ("user", "libra", "phonon", "noise", "recorded"))
            r_txt = " / ".join(f"{k}={rc.get(k, 0)}" for k in ("user", "libra", "phonon", "noise", "recorded"))
            lines.append(f"| {label} | {mode} | {u_txt} | {r_txt} |")
    for mode in ("text", "audio2"):
        u_total = {}
        r_total = {}
        for run_name in ("main", "core"):
            meta = data[mode][run_name].get("meta", {})
            for k, v in meta.get("input_source_counts", {}).items():
                u_total[k] = u_total.get(k, 0) + v
            for k, v in meta.get("input_source_row_counts", {}).items():
                r_total[k] = r_total.get(k, 0) + v
        u_txt = " / ".join(f"{k}={u_total.get(k, 0)}" for k in ("user", "libra", "phonon", "noise", "recorded"))
        r_txt = " / ".join(f"{k}={r_total.get(k, 0)}" for k in ("user", "libra", "phonon", "noise", "recorded"))
        lines.append(f"| Both runs combined | {mode} | {u_txt} | {r_txt} |")
    lines += ["", "## Decision-rule gate table", ""]
    gates_text = data["text"]["gates"]
    gates_a2 = data["audio2"]["gates"]
    prev = load_prev_gates()
    lines += [
        f"| Hard gate | Rule | T (text) | T status | A2 (audio2) | A2 status | {PREV_DATE} Phonon T | {PREV_DATE} Phonon A2 |",
        "|---|---|---|---|---|---|---|---|",
    ]
    for gt, ga in zip(gates_text, gates_a2):
        assert gt["gate"] == ga["gate"]
        pg = prev.get(gt["gate"], {})
        lines.append(
            f"| {gt['gate']} | {gt['rule']} | {gt['value']} | {'PASS' if gt['pass'] else 'FAIL'} | "
            f"{ga['value']} | {'PASS' if ga['pass'] else 'FAIL'} | "
            f"{pg.get('t', 'n/a')} | {pg.get('a2', 'n/a')} |")
    prev_suites = load_prev_suites()
    lines += ["", "### Notable differences vs the 2026-12-17 Phonon run", ""]
    lines += [
        "- Inputs: 2026-12-17 used Phonon synthesis for every speech input (`user_voice_count=0`); this run uses",
        "  the user's 10 chat recordings plus Libra-TTS for all other speech inputs (`phonon=0`).",
    ]
    for mode, mode_name in (("text", "T"), ("audio2", "A2")):
        flips = []
        for g in data[mode]["gates"]:
            pg = prev.get(g["gate"])
            if pg is None:
                continue
            old_pass = pg["t_pass"] if mode == "text" else pg["a2_pass"]
            if bool(old_pass) != bool(g["pass"]):
                flips.append(f"{g['gate']}: {'PASS' if old_pass else 'FAIL'}→{'PASS' if g['pass'] else 'FAIL'}")
        lines.append(f"- {mode_name} gate flips: " + ("; ".join(flips) if flips else "none") + ".")
    for mode in ("text", "audio2"):
        changes = []
        for sid, label in SUITES:
            cur = data[mode]["per_suite"].get(sid)
            old = prev_suites.get((label, mode))
            if not cur or not old:
                continue
            cur_pass = f"{cur['passed']}/{cur['turns']}"
            cur_route = f"{cur['route_ok']}/{cur['turns']}"
            if cur_pass != old[0] or cur_route != old[1]:
                changes.append(f"{label} {old[0]}→{cur_pass} pass, {old[1]}→{cur_route} route")
        if changes:
            lines.append(f"- {mode} per-suite changes: " + "; ".join(changes) + ".")
    lines += [
        "- Input-source changes that affected routing are recorded as measured behavior, not candidate fixes",
        "  (e.g. user-voice chat recordings and Libra voices replace the Phonon inputs).",
        "",
        "Gate notes:",
        "- False actions = local-expected items routed elsewhere (suites 1–14); wrong-tool routing in",
        "  suites 4–9 is shown under the missed-request gate and per-suite route column.",
        "- I1–I8 are item-level passes in suite 12 (all rows of an item must pass); I9/I10 are reported",
        "  in the interruption facts below.",
        "- Old audio stop is measured from the server's `barge`/`cancelled` message arrival to the last",
        "  old-turn audio frame received by the client, with a 300 ms drain after the decision; the table",
        "  also shows the signed last-frame offset (negative = old audio had already stopped before the",
        "  decision arrived) and the number of old-turn frames received after the decision.",
        "- Resume latency is the real-time playback-clock silence between the end of the side answer's",
        "  audio and the first resumed audio sample; the forced backchannel/noise resume is the first-audio",
        "  time of the resumed turn; the table also shows I8 resume-request first-audio time.",
        "- 30-minute soak growth is last–first RSS sample; PASS requires peak ≤ 3500 MB, growth ≤ 200 MB,",
        "  and the overall run peak ≤ 3500 MB.",
        "",
        "## Tie-break facts",
        "",
        "### Interruption quality (suite 12)",
        "",
        "| Kind | T pass | A2 pass |",
        "|---|---|---|",
    ]
    for k in ["I1", "I2", "I3", "I4", "I5", "I6", "I7", "I8", "I9", "I10"]:
        a = data["text"]["kind_stats"][k]
        b = data["audio2"]["kind_stats"][k]
        lines.append(f"| {k} | {a['ok']}/{a['total']} ({a['pct']}%) | {b['ok']}/{b['total']} ({b['pct']}%) |")
    lines += ["", "| Fact | T (text) | A2 (audio2) |", "|---|---|---|"]
    for key, label in [("i2_judge", "I2 judged resume means (continues / no_restart / natural, n)")]:
        ta, tb = data["text"][key], data["audio2"][key]
        lines.append(f"| {label} | {ta['continues']} / {ta['no_restart']} / {ta['natural']} (n={ta['n']}) | "
                     f"{tb['continues']} / {tb['no_restart']} / {tb['natural']} (n={tb['n']}) |")
    ta, tb = data["text"]["backchannel"], data["audio2"]["backchannel"]
    lines.append(f"| Backchannel/noise forced-resume verbatim pass | {ta['verbatim_ok']}/{ta['total']} | "
                 f"{tb['verbatim_ok']}/{tb['total']} |")
    lines.append(f"| Suite 12 failing turns | {data['text']['per_suite'].get('12-interruptions', {}).get('passed')}/"
                 f"{data['text']['per_suite'].get('12-interruptions', {}).get('turns')} | "
                 f"{data['audio2']['per_suite'].get('12-interruptions', {}).get('passed')}/"
                 f"{data['audio2']['per_suite'].get('12-interruptions', {}).get('turns')} |")
    lines += ["", "### Routing accuracy", "", "| Area | T (text) | A2 (audio2) |", "|---|---|---|"]
    for sid in ["04-projects", "05-sessions", "06-new-sessions", "07-approvals", "08-status", "09-live-data"]:
        a = data["text"]["per_suite"].get(sid, {})
        b = data["audio2"]["per_suite"].get(sid, {})
        lines.append(f"| Suite {a.get('label', sid)} route ok | {a.get('route_ok')}/{a.get('turns')} | "
                     f"{b.get('route_ok')}/{b.get('turns')} |")
    a = data["text"]["per_suite"].get("15-through-core", {})
    b = data["audio2"]["per_suite"].get("15-through-core", {})
    lines.append(f"| Suite 15 through Core pass | {a.get('passed')}/{a.get('turns')} | {b.get('passed')}/{b.get('turns')} |")
    cells = []
    for mode in ("text", "audio2"):
        tot = sum(s["turns"] for s in data[mode]["per_suite"].values())
        ok = sum(s["route_ok"] for s in data[mode]["per_suite"].values())
        cells.append(f"{ok}/{tot} = {round(100.0*ok/tot,1)}%")
    lines.append(f"| All suites route ok | {cells[0]} | {cells[1]} |")
    lines += ["", "### Latency", "", "| Metric | T (text) | A2 (audio2) |", "|---|---|---|"]
    for mode_key, name in (("text", "T"), ("audio2", "A2")):
        pass
    ta, tb = data["text"]["local_lat"], data["audio2"]["local_lat"]
    lines.append(f"| Local reply first audio median / p90 (all local-expected local replies, n) | "
                 f"{ta['median']} / {ta['p90']} ms (n={ta['n']}) | {tb['median']} / {tb['p90']} ms (n={tb['n']}) |")
    for sid in ["01-chat", "02-knowledge", "03-longform", "13-tone"]:
        sa = data["text"]["per_suite"].get(sid, {})
        sb = data["audio2"]["per_suite"].get(sid, {})
        lines.append(f"| {sa.get('label', sid)} first audio median / p90 | "
                     f"{sa.get('first_median')} / {sa.get('first_p90')} ms | "
                     f"{sb.get('first_median')} / {sb.get('first_p90')} ms |")
    lines += ["", "### Memory", "", "| Metric | T (text) | A2 (audio2) |", "|---|---|---|"]
    for mode in ("text", "audio2"):
        pass
    st, sa = data["text"]["soak"], data["audio2"]["soak"]
    lines.append(f"| 30-min soak peak / growth (MB) | {st.get('rss_mb')} / {st.get('rss_growth_mb')} | "
                 f"{sa.get('rss_mb')} / {sa.get('rss_growth_mb')} |")
    lines.append(f"| 30-min soak turns / latency first→last (ms) | {st.get('soak_turns')} / "
                 f"{st.get('latency_first_ms')}→{st.get('latency_last_ms')} | {sa.get('soak_turns')} / "
                 f"{sa.get('latency_first_ms')}→{sa.get('latency_last_ms')} |")
    lines.append(f"| Overall run peak RSS (MB) | {data['text']['overall_peak']} | {data['audio2']['overall_peak']} |")
    lines += [
        "",
        "## Measurement notes and fixes",
        "",
        "- Old-audio stop timing is now measured from the server's `barge`/`cancelled` message to the",
        "  last old-turn audio frame received by the client, across barge, cancel and new-turn paths.",
        "- Resume latency is now measured on the real-time playback clock from the end of the side",
        "  answer's audio to the first resumed audio sample (and the resumed audio arrival time relative",
        "  to the end of the side answer), replacing the receive-time estimate that always read 0.",
        "- The scripted Core seed (`nexus-core/scripts/scripted_manager_core.py`) now removes an approval",
        "  from `runtime.approvals` when its future is answered: verified directly (before: 2 pending,",
        "  after answering one: 1 pending).",
        "- Harness bug found and fixed during the run (`evals/client.py`): `run_turn` put messages for a",
        "  previous turn back into its stash and immediately re-read them in a loop, so I7 late-answer/forget",
        "  turns timed out. The text suite 12 was rerun with the fixed client; the rerun rows replace the",
        "  affected text suite 12 rows in this report.",
        "- No `lfm_voice/*` code was changed. A2's weak I2 resume is recorded as measured behavior, not a fix.",
        "- Tone suite inputs use Libra styles mapped from each item's tone (excited→excited, sad→sad,",
        "  annoyed→serious, sarcastic→wry); the remaining 319 speech inputs use neutral style at normal pace.",
        "- Voice rotation across all 8 Libra voices by item id is recorded per cache entry in",
        "  `lfm-voice/evals/out/libra/index.json` (gitignored).",
        "",
        "## Listening pack",
        "",
        "- Not regenerated: `evals/listening.py` drives its own run and does not read the evaluation",
        "  results, and its input keys are not part of this run's input accounting. The 2026-12-17",
        "  listening pack remains at `lfm-voice/evals/out/listening/` if present.",
        "",
    ]
    return "\n".join(lines) + "\n"


def main():
    data = {mode: analyze(mode) for mode in ("text", "audio2")}
    lines = render(data)
    out = REPORTS / f"manager-voice-eval-{DATE}-libra.md"
    out.write_text(lines)
    for mode in data:
        print("==", mode)
        for g in data[mode]["gates"]:
            print(("PASS" if g["pass"] else "FAIL"), "|", g["gate"], "|", g["value"])
    print("WROTE", out)


if __name__ == "__main__":
    main()
