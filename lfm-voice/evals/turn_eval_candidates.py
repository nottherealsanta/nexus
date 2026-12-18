"""Evaluate end-of-turn candidates on suite 17 against the current combo baseline.

Reuses turn_eval's fixtures, metrics style and TurnDetector replay, adding the
Pikaia and OpenHRI adapters. Baseline rows delegate to turn_eval.evaluate.

Run from lfm-voice/:
    uv run python evals/turn_eval_candidates.py
    uv run python evals/turn_eval_candidates.py --rss
"""
from __future__ import annotations

import argparse
import json
import os
import sys
import time
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
LFM = HERE.parent
for entry in (LFM, HERE):
    if str(entry) not in sys.path:
        sys.path.insert(0, str(entry))

os.environ.setdefault("HF_HUB_OFFLINE", "1")
os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")

import turn_eval as T  # noqa: E402

FRAME_SAMPLES = T.FRAME_SAMPLES
SAMPLE_RATE = T.SAMPLE_RATE
LATE_S = 1.2
TURN_THRESHOLD = 0.60
BASE_ROWS = ("turnsense", "smartturn-fp32", "combo-or-late-1200:0.9")
DEFAULT_MODELS = ",".join(
    BASE_ROWS
    + (
        "pikaia@0.5", "pikaia@0.7", "pikaia@0.9",
        "combo-pikaia@0.7", "combo-pikaia@0.9",
        "openhri-far10", "openhri-far15",
        "combo-openhri-far10", "combo-openhri-far15",
    )
)
RSS_MODELS = (
    "turnsense", "smartturn-fp32", "pikaia", "openhri",
    "combo", "combo-pikaia", "combo-openhri",
)


def openhri_offset(trailing_s: float) -> int:
    """Map our two check times to OpenHRI's published offsets.

    OpenHRI fits thresholds at 0.2 / 0.5 / 1.2 s of silence and commits at the first
    offset whose P(complete) >= theta. Our detector's first check at 380 ms stands in
    for its first (0.2 s) check; the 0.5 s check lies between our two checks and is
    not separately run; the 1200 ms check is its 1.2 s check exactly.
    """
    if trailing_s < 0.5:
        return 0
    if trailing_s < LATE_S - 1e-6:
        return 1
    return 2


def replay_candidate(audio, check_fn):
    from collections import deque  # noqa: F401

    td = T.TurnDetector()
    n_frames = len(audio) // FRAME_SAMPLES
    inference_ms: list[float] = []
    checks = []
    finish_frame = None
    finish_reason = None
    for idx in range(n_frames):
        frame = audio[idx * FRAME_SAMPLES:(idx + 1) * FRAME_SAMPLES]
        fallback_seen = False
        for kind, payload in td.frame(frame):
            if kind == "Fallback":
                fallback_seen = True
            elif kind == "Check":
                check_id, samples = payload
                trailing_s = td.trailing * FRAME_SAMPLES / SAMPLE_RATE
                started = time.perf_counter()
                finished, detail = check_fn(samples, trailing_s)
                inference_ms.append((time.perf_counter() - started) * 1000.0)
                checks.append({"time_s": (idx + 1) * FRAME_SAMPLES / SAMPLE_RATE,
                               "finished": bool(finished), "trailing_s": round(trailing_s, 3),
                               **detail})
                for sub_kind, sub_payload in td.check_result(check_id, finished):
                    if sub_kind == "Send":
                        finish_frame = idx
                        finish_reason = "positive"
                        break
            elif kind == "Send":
                if finish_frame is None:
                    finish_frame = idx
                    finish_reason = "fallback" if fallback_seen else "max_capture"
        if finish_frame is not None:
            break
    finish_time = None if finish_frame is None else (finish_frame + 1) * FRAME_SAMPLES / SAMPLE_RATE
    return {"finish_time_s": finish_time, "reason": finish_reason,
            "checks": checks, "inference_ms": inference_ms}


def summarize(name: str, threshold, results: list[dict]) -> dict:
    incomplete = [r for r in results if r["kind"] == "incomplete"]
    complete = [r for r in results if r["kind"] == "complete"]
    premature = [r for r in incomplete if r["premature"]]
    sets = {}
    for set_name in ("standalone", "spliced"):
        rows = [r for r in incomplete if r["incomplete_set"] == set_name]
        if not rows:
            continue
        cut = [r for r in rows if r["premature"]]
        sets[set_name] = {
            "count": len(rows),
            "premature_count": len(cut),
            "premature_rate": len(cut) / len(rows),
            "premature_ids": [r["id"] for r in cut],
        }
    fallbacks = [r for r in results if r["reason"] == "fallback"]
    complete_fallbacks = [r for r in complete if r["reason"] == "fallback"]
    timeouts = [r for r in complete if r["timeout"]]
    latencies = [r["latency_s"] for r in complete if r["latency_s"] is not None]
    times = [t for r in results for t in r["inference_ms"]]
    return {
        "model": name,
        "threshold": threshold,
        "items": len(results),
        "incomplete": len(incomplete),
        "complete": len(complete),
        "premature_count": len(premature),
        "premature_rate": len(premature) / len(incomplete) if incomplete else 0.0,
        "premature_ids": [r["id"] for r in premature],
        "sets": sets,
        "latency_median_s": float(np.median(latencies)) if latencies else None,
        "latency_p90_s": float(np.percentile(latencies, 90)) if latencies else None,
        "latency_mean_s": float(np.mean(latencies)) if latencies else None,
        "latency_max_s": float(np.max(latencies)) if latencies else None,
        "fallback_count": len(fallbacks),
        "fallback_rate": len(fallbacks) / len(results) if results else 0.0,
        "fallback_ids": [r["id"] for r in fallbacks],
        "complete_fallback_count": len(complete_fallbacks),
        "complete_fallback_rate": len(complete_fallbacks) / len(complete) if complete else 0.0,
        "complete_fallback_ids": [r["id"] for r in complete_fallbacks],
        "timeout_ids": [r["id"] for r in timeouts],
        "inference_checks": len(times),
        "inference_median_ms": float(np.median(times)) if times else None,
        "inference_p90_ms": float(np.percentile(times, 90)) if times else None,
    }


def evaluate_candidate(name: str, fixtures: list[dict]) -> dict:
    from lfm_voice.turn_candidates import OPENHRI_RULES, OpenHRIStreaming, PikaiaTurn
    from lfm_voice.turnsense import TurnSense

    if name in BASE_ROWS:
        return T.evaluate(name, fixtures)

    if name.startswith("pikaia@"):
        threshold = float(name.split("@", 1)[1])
        model = PikaiaTurn(threshold=threshold)

        def check(samples, trailing_s):
            label, score = model.classify(samples)
            return score >= threshold, {"score": round(score, 4)}

        threshold_out = threshold
    elif name.startswith("combo-pikaia@"):
        threshold = float(name.split("@", 1)[1])
        turn = TurnSense()
        pikaia = PikaiaTurn(threshold=threshold)

        def check(samples, trailing_s):
            label, score = turn.classify(samples)
            turn_ok = label == "complete" and score >= TURN_THRESHOLD
            smart_score = None
            if turn_ok:
                finished = True
            elif trailing_s + 1e-9 >= LATE_S:
                _, smart_score = pikaia.classify(samples)
                finished = smart_score >= threshold
            else:
                finished = False
            return finished, {
                "turn_score": round(float(score), 4), "turn_label": label,
                "smart_score": None if smart_score is None else round(float(smart_score), 4),
            }

        threshold_out = threshold
    elif name.startswith("openhri-") or name.startswith("combo-openhri-"):
        combo = name.startswith("combo-openhri-")
        rule = name.split("-")[-1]
        if rule not in OPENHRI_RULES:
            raise ValueError(f"unknown OpenHRI rule {rule!r}")
        thetas = OPENHRI_RULES[rule]
        openhri = OpenHRIStreaming()
        turn = TurnSense() if combo else None

        if combo:
            def check(samples, trailing_s):
                label, score = turn.classify(samples)
                turn_ok = label == "complete" and score >= TURN_THRESHOLD
                smart_score = None
                offset = None
                if turn_ok:
                    finished = True
                elif trailing_s + 1e-9 >= LATE_S:
                    offset = openhri_offset(trailing_s)
                    smart_score, _ = openhri.score(samples, tau=trailing_s)
                    finished = smart_score >= thetas[offset]
                else:
                    finished = False
                return finished, {
                    "turn_score": round(float(score), 4), "turn_label": label,
                    "smart_score": None if smart_score is None else round(float(smart_score), 4),
                    "offset": offset,
                }
        else:
            def check(samples, trailing_s):
                offset = openhri_offset(trailing_s)
                score, _ = openhri.score(samples, tau=trailing_s)
                return score >= thetas[offset], {"score": round(score, 4), "offset": offset}

        threshold_out = list(thetas)
    else:
        raise ValueError(f"unknown model {name!r}")

    results = []
    for fixture in fixtures:
        run = replay_candidate(fixture["audio"], check)
        row = {"id": fixture["id"], "kind": fixture["kind"],
               "incomplete_set": fixture.get("incomplete_set"), **run}
        if fixture["kind"] == "incomplete":
            ft = run["finish_time_s"]
            row["premature"] = ft is not None and ft < fixture["continuation_start_s"]
            row["finished_before_cont_end"] = ft is not None and ft < fixture["continuation_end_s"]
            row["continuation_start_s"] = fixture["continuation_start_s"]
        else:
            end_speech = T.last_loud_frame(fixture["audio"], fixture["speech_start_s"], fixture["speech_end_s"])
            ft = run["finish_time_s"]
            row["latency_s"] = None if ft is None else ft - end_speech
            row["timeout"] = ft is None
            row["category"] = fixture.get("category")
        results.append(row)
    return {"summary": summarize(name, threshold_out, results), "items": results}


def _rss_child(name: str) -> int:
    import psutil

    import torch  # noqa: F401
    import transformers  # noqa: F401
    from lfm_voice.smartturn import SmartTurn
    from lfm_voice.turnsense import TurnSense
    from lfm_voice.turn_candidates import OpenHRIStreaming, PikaiaTurn

    proc = psutil.Process()
    audio = np.zeros(SAMPLE_RATE, dtype=np.float32)
    before = proc.memory_info().rss
    if name == "turnsense":
        m = TurnSense(); m.classify(audio)
    elif name == "smartturn-fp32":
        m = SmartTurn(variant="fp32"); m.classify(audio)
    elif name == "pikaia":
        m = PikaiaTurn(1.0); m.classify(audio)
    elif name == "openhri":
        m = OpenHRIStreaming(); m.score(audio, 0.38)
    elif name == "combo":
        m = TurnSense(); m.classify(audio)
        m = SmartTurn(variant="fp32"); m.classify(audio)
    elif name == "combo-pikaia":
        m = TurnSense(); m.classify(audio)
        m = PikaiaTurn(0.9); m.classify(audio)
    elif name == "combo-openhri":
        m = TurnSense(); m.classify(audio)
        m = OpenHRIStreaming(); m.score(audio, 0.38)
    else:
        raise ValueError(name)
    after = proc.memory_info().rss
    print(json.dumps({"model": name, "rss_added_mb": (after - before) / (1024 * 1024)}))
    return 0


def measure_rss(names) -> dict:
    import subprocess

    out = {}
    for name in names:
        proc = subprocess.run(
            [sys.executable, str(Path(__file__).resolve()), "--rss-model", name],
            capture_output=True, text=True, check=True,
            env={**os.environ, "PYTHONPATH": str(LFM)},
        )
        line = [ln for ln in proc.stdout.splitlines() if ln.startswith("{")][-1]
        out[name] = json.loads(line)["rss_added_mb"]
    print("\nRSS added (torch+transformers already imported):")
    for name, mb in out.items():
        print(f"  {name:18} +{mb:.1f} MB")
    return out


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--models", default=DEFAULT_MODELS)
    ap.add_argument("--incomplete-set", choices=("standalone", "spliced", "both"), default="both")
    ap.add_argument("--json", type=Path, default=None)
    ap.add_argument("--rss", action="store_true", help="measure and print RSS added per model")
    ap.add_argument("--rss-models", default=",".join(RSS_MODELS))
    ap.add_argument("--rss-model", default=None, help=argparse.SUPPRESS)
    args = ap.parse_args(argv)
    if args.rss_model:
        return _rss_child(args.rss_model)

    fixtures, splice_info = T.build_fixtures(args.incomplete_set)
    print(f"fixtures: {len(fixtures)} items "
          f"({sum(f['kind'] == 'incomplete' for f in fixtures)} incomplete, "
          f"{sum(f['kind'] == 'complete' for f in fixtures)} complete)", flush=True)
    outputs = []
    for name in [m.strip() for m in args.models.split(",") if m.strip()]:
        started = time.perf_counter()
        result = evaluate_candidate(name, fixtures)
        outputs.append(result)
        s = result["summary"]
        set_text = " ".join(
            f"{set_name}={v['premature_count']}/{v['count']} ({100 * v['premature_rate']:.1f}%)"
            for set_name, v in s["sets"].items()
        )
        print(f"\n{name}: {set_text} "
              f"latency_median={T.fmt(s['latency_median_s'], 3, 's')} "
              f"latency_p90={T.fmt(s['latency_p90_s'], 3, 's')} "
              f"latency_mean={T.fmt(s['latency_mean_s'], 3, 's')} "
              f"complete_fallback={s['complete_fallback_count']}/{s['complete']} "
              f"({100 * s['complete_fallback_rate']:.1f}%) "
              f"inference_median={T.fmt(s['inference_median_ms'], 1, 'ms')} "
              f"p90={T.fmt(s['inference_p90_ms'], 1, 'ms')} ({time.perf_counter() - started:.1f}s)",
              flush=True)
        for set_name, v in s["sets"].items():
            if v["premature_ids"]:
                print(f"  {set_name} premature:", ", ".join(v["premature_ids"]), flush=True)
        if s["complete_fallback_ids"]:
            print("  complete fallback:", ", ".join(s["complete_fallback_ids"]), flush=True)
    print("\nmodel                      standalone premature  spliced premature  latency med / p90 / mean     complete fallback  inference med / p90")
    for result in outputs:
        s = result["summary"]

        def pcell(set_name):
            v = s["sets"].get(set_name)
            if not v:
                return "n/a"
            return f"{100 * v['premature_rate']:5.1f}% ({v['premature_count']:2}/{v['count']})"

        print(f"{s['model']:26} {pcell('standalone'):22} {pcell('spliced'):18} "
              f"{T.fmt(s['latency_median_s'], 3)} / {T.fmt(s['latency_p90_s'], 3)} / {T.fmt(s['latency_mean_s'], 3)} s     "
              f"{100 * s['complete_fallback_rate']:5.1f}% ({s['complete_fallback_count']:2}/{s['complete']})  "
              f"{T.fmt(s['inference_median_ms'], 1)} / {T.fmt(s['inference_p90_ms'], 1)} ms")
    if args.rss:
        measure_rss([m.strip() for m in args.rss_models.split(",") if m.strip()])
    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(outputs, indent=2) + "\n")
        print(f"wrote {args.json}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
