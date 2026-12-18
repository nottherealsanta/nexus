"""Streaming end-of-turn evaluation against suite 17 (Manager voice turn check).

Replays the Rust client's TurnDetector logic (nexus-voice/src/turn.rs): 20 ms RMS
frames, check after 19 silent frames (380 ms), a second check at 60 silent
frames (1200 ms), fallback at 125 frames (2.5 s).
Fixtures are assembled from the Libra cache and replayed in simulated real time;
the selected classifier is called in-process (the same classify() + threshold
the /turn-check endpoint uses, without importing the heavy audio server).

Run from lfm-voice/:
    uv run python evals/turn_eval.py --models turnsense,smartturn-int8,smartturn-fp32
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
import time
from collections import deque
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
LFM = HERE.parent
for entry in (LFM, HERE):
    if str(entry) not in sys.path:
        sys.path.insert(0, str(entry))

os.environ.setdefault("HF_HUB_OFFLINE", "1")
os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")

import synth as S  # noqa: E402

SAMPLE_RATE = 16000
FRAME_SAMPLES = 320
CHECK_AFTER = 19
LATE_CHECK_AFTER = 60
FALLBACK = 125
MAX_CAPTURE = 750
MAX_PAUSE = 60
WINDOW_SAMPLES = 8 * SAMPLE_RATE
PREPEND_SILENCE_S = 0.8
APPEND_SILENCE_S = 3.0
SUITE_PATH = HERE / "suites" / "17-end-of-turn.json"
USER_WAVS = HERE / "user_wavs"
SPLICED_DIR = HERE / "out" / "spliced"
ASR_MODEL = "openai/whisper-base.en"
ASR_REVISION = "911407f4214e0e1d82085af863093ec0b66f9cd6"
CHECK_TURN_NAMES = [
    "test-question", "test-followup", "test-unrelated", "test-first-recall",
    "test-hmm", "test-umm", "test-incomplete", "test-filler-prefix",
]


class TurnDetector:
    """Python port of nexus-voice/src/turn.rs TurnDetector (playing/trelis/guard off)."""

    def __init__(self, extra_checks=()):
        self.extra_checks = set(extra_checks)
        self.noise: deque[float] = deque(maxlen=60)
        self.floor: float | None = None
        self.noise_tick = 0
        self.calibrated = False
        self.recent: deque[np.ndarray] = deque()
        self.capture: list[np.ndarray] | None = None
        self.voiced = 0
        self.trailing = 0
        self.buffered = 0
        self.loud_run = 0
        self.pause = 0
        self.capture_id = 0

    def reset_capture(self):
        self.capture = None
        self.recent.clear()
        self.voiced = 0
        self.capture_id += 1

    def begin(self):
        self.capture = list(self.recent)
        self.trailing = 0
        self.buffered = 0
        self.pause = 0
        self.loud_run = 0
        self.capture_id += 1

    def audio(self) -> np.ndarray:
        capture = self.capture
        end = len(capture) - max(self.buffered - 8, 0)
        if end <= 0:
            return np.zeros(0, dtype=np.float32)
        return np.concatenate(capture[:end]).astype(np.float32)

    def finish(self, out: list):
        if self.capture is not None and self.voiced >= 7:
            out.append(("Send", self.audio()))
            self.reset_capture()

    def check_result(self, check_id: int, finished: bool) -> list:
        out = []
        base = (self.capture_id * 1024 + self.pause) & 0xFFFFFFFFFFFFFFFF
        if (check_id >> 1) == base and finished and self.loud_run == 0:
            self.finish(out)
        return out

    def frame(self, frame: np.ndarray, playing=False, audible=False, active_turn=False, trelis=False, guarded=False) -> list:
        out = []
        if guarded and self.capture is None:
            self.voiced = 0
            return out
        rms = float(np.sqrt(np.mean(frame.astype(np.float64) ** 2)))
        if not playing:
            self.noise.append(rms)
            if len(self.noise) < 15:
                return out
            self.noise_tick += 1
            if self.floor is None or self.noise_tick >= 5:
                ordered = sorted(self.noise)
                estimate = ordered[len(ordered) // 5]
                if self.capture is not None:
                    self.floor = min(self.floor if self.floor is not None else estimate, estimate)
                else:
                    self.floor = estimate
                self.noise_tick = 0
            if not self.calibrated:
                self.calibrated = True
        floor = self.floor or 0.0
        threshold = max(0.020 if playing else 0.012, floor * 1.7, floor + 0.004)
        loud = rms > threshold
        if self.capture is None:
            self.recent.append(frame)
            max_recent = 30 if trelis and playing else 10
            if len(self.recent) > max_recent:
                self.recent.popleft()
            if trelis:
                if playing:
                    return out
            self.voiced = self.voiced + 1 if loud else 0
            if self.voiced >= (5 if playing else 3):
                if active_turn:
                    out.append(("Interrupt", None))
                self.begin()
                out.append(("CaptureStarted", None))
            return out
        if len(self.capture) >= MAX_CAPTURE:
            if self.voiced >= 7:
                self.finish(out)
            else:
                self.reset_capture()
            return out
        self.loud_run = self.loud_run + 1 if loud else 0
        speaking = loud and (self.trailing == 0 or self.loud_run >= 3)
        if speaking:
            self.capture.append(frame)
            self.voiced += self.loud_run if self.trailing > 0 else 1
            self.buffered = 0
            if self.trailing > 0:
                self.pause += 1
        elif loud or self.buffered < MAX_PAUSE:
            self.capture.append(frame)
            self.buffered += 1
        self.trailing = 0 if speaking else self.trailing + 1
        if self.trailing >= FALLBACK and self.loud_run == 0:
            if self.voiced >= 7:
                out.append(("Fallback", None))
                self.finish(out)
            else:
                self.reset_capture()
        elif self.trailing == CHECK_AFTER or self.trailing == LATE_CHECK_AFTER or self.trailing in self.extra_checks:
            if self.voiced >= 7:
                samples = self.audio()
                samples = samples[max(len(samples) - 128000, 0):]
                base = (self.capture_id * 1024 + self.pause) & 0xFFFFFFFFFFFFFFFF
                check_id = (base * 2 + (0 if self.trailing == CHECK_AFTER else 1)) & 0xFFFFFFFFFFFFFFFF
                out.append(("Check", (check_id, samples)))
            else:
                self.reset_capture()
        return out


def trim_silence(x: np.ndarray, threshold=0.006, pad_frames=1) -> np.ndarray:
    n = len(x) // FRAME_SAMPLES
    if n == 0:
        return x
    frames = x[:n * FRAME_SAMPLES].reshape(n, FRAME_SAMPLES)
    energy = np.sqrt(np.mean(frames.astype(np.float64) ** 2, axis=1))
    loud = np.flatnonzero(energy > threshold)
    if not len(loud):
        return x
    start = max(int(loud[0]) - pad_frames, 0) * FRAME_SAMPLES
    end = min(int(loud[-1]) + 1 + pad_frames, n) * FRAME_SAMPLES
    return x[start:end]


def libra_audio(item_id: str, text: str) -> np.ndarray:
    spec = S.libra_spec({"id": item_id, "text": text})
    path = S.LIBRA_CACHE / f"{spec['key']}.wav"
    if not path.exists():
        raise FileNotFoundError(
            f"Libra cache entry missing for {item_id} {text!r} (key {spec['key']}): "
            f"run `uv run --project ~/repos/nexus-wake/training python lfm-voice/evals/libra_synth.py`"
        )
    return np.asarray(S.read_wav16(path), dtype=np.float32)


def silence(seconds: float) -> np.ndarray:
    return np.zeros(int(round(seconds * SAMPLE_RATE)), dtype=np.float32)


def word_tokens(text: str) -> list[str]:
    return re.findall(r"[a-z0-9']+", text.lower())


def load_asr():
    from huggingface_hub import snapshot_download
    from transformers import pipeline

    model_dir = snapshot_download(ASR_MODEL, revision=ASR_REVISION, local_files_only=True)
    return pipeline("automatic-speech-recognition", model=model_dir, device="cpu")


def splice_incomplete(item: dict, asr_box) -> dict | None:
    full_text = f"{item['pre']} {item['continuation']}"
    full = libra_audio(item["id"], full_text)
    pre_tokens = word_tokens(item["pre"])
    expected = pre_tokens + word_tokens(item["continuation"])
    key = hashlib.sha256(
        f"{full_text}|{item['pause_s']}|{ASR_MODEL}|{ASR_REVISION}".encode()
    ).hexdigest()[:12]
    wav_path = SPLICED_DIR / f"{item['id']}-{key}.wav"
    meta_path = SPLICED_DIR / f"{item['id']}-{key}.json"
    if wav_path.exists() and meta_path.exists():
        meta = json.loads(meta_path.read_text())
        meta["audio"] = np.asarray(S.read_wav16(wav_path), dtype=np.float32)
        return meta
    if asr_box[0] is None:
        asr_box[0] = load_asr()
    result = asr_box[0]({"array": full.astype(np.float32), "sampling_rate": SAMPLE_RATE}, return_timestamps="word")
    chunks = result.get("chunks") or []
    asr_tokens: list[str] = []
    token_chunks: list[int] = []
    for chunk_index, chunk in enumerate(chunks):
        for token in word_tokens(chunk.get("text", "")):
            asr_tokens.append(token)
            token_chunks.append(chunk_index)
    if len(asr_tokens) != len(expected) or asr_tokens[:len(pre_tokens)] != pre_tokens:
        return {"skipped": True, "id": item["id"], "asr_words": asr_tokens, "expected_words": expected}
    last_chunk = chunks[token_chunks[len(pre_tokens) - 1]]
    end = last_chunk.get("timestamp", (None, None))[1]
    if end is None:
        return {"skipped": True, "id": item["id"], "reason": "missing word end timestamp"}
    cut_sample = int(round(float(end) * SAMPLE_RATE))
    if cut_sample <= 0 or cut_sample >= len(full):
        return {"skipped": True, "id": item["id"], "reason": f"cut {cut_sample} outside clip {len(full)}"}
    pause_samples = int(round(float(item["pause_s"]) * SAMPLE_RATE))
    spliced = np.concatenate([full[:cut_sample], np.zeros(pause_samples, dtype=np.float32), full[cut_sample:]])
    SPLICED_DIR.mkdir(parents=True, exist_ok=True)
    S.write_wav16(wav_path, np.clip(spliced, -1, 1).astype(np.float32))
    standalone = trim_silence(libra_audio(item["id"], item["pre"]))
    spliced_pre = trim_silence(full[:cut_sample])
    meta = {
        "id": item["id"], "pre": item["pre"], "continuation": item["continuation"],
        "full_text": full_text, "pause_s": float(item["pause_s"]),
        "asr_model": ASR_MODEL, "asr_revision": ASR_REVISION,
        "cut_time_s": float(end), "cut_sample": cut_sample, "pause_samples": pause_samples,
        "standalone_pre_s": len(standalone) / SAMPLE_RATE,
        "spliced_pre_s": len(spliced_pre) / SAMPLE_RATE,
        "wav": wav_path.name,
    }
    meta_path.write_text(json.dumps(meta, indent=2) + "\n")
    meta["audio"] = np.asarray(S.read_wav16(wav_path), dtype=np.float32)
    return meta


def build_fixtures(incomplete_set: str = "both") -> tuple[list[dict], dict | None]:
    suite = json.loads(SUITE_PATH.read_text())
    fixtures = []
    spliced_items = []
    asr_box = [None]
    for item in suite["items"]:
        if item["kind"] == "incomplete":
            if incomplete_set in ("standalone", "both"):
                pre = trim_silence(libra_audio(item["id"], item["pre"]))
                cont = trim_silence(libra_audio(item["id"], item["continuation"]))
                prefix = silence(PREPEND_SILENCE_S)
                pause = silence(float(item["pause_s"]))
                audio = np.concatenate([prefix, pre, pause, cont, silence(APPEND_SILENCE_S)])
                cont_start_s = (len(prefix) + len(pre) + len(pause)) / SAMPLE_RATE
                cont_end_s = cont_start_s + len(cont) / SAMPLE_RATE
                fixtures.append({
                    "id": item["id"], "kind": "incomplete", "incomplete_set": "standalone",
                    "audio": audio,
                    "continuation_start_s": cont_start_s, "continuation_end_s": cont_end_s,
                    "speech_start_s": (len(prefix)) / SAMPLE_RATE,
                    "pause_s": float(item["pause_s"]),
                })
            if incomplete_set in ("spliced", "both"):
                meta = splice_incomplete(item, asr_box)
                if meta and meta.get("skipped"):
                    spliced_items.append(meta)
                elif meta:
                    spliced_items.append(meta)
                    spliced = meta["audio"]
                    prefix = silence(PREPEND_SILENCE_S)
                    audio = np.concatenate([prefix, spliced, silence(APPEND_SILENCE_S)])
                    cont_start_s = (len(prefix) + meta["cut_sample"] + meta["pause_samples"]) / SAMPLE_RATE
                    cont_end_s = (len(prefix) + len(spliced)) / SAMPLE_RATE
                    fixtures.append({
                        "id": item["id"], "kind": "incomplete", "incomplete_set": "spliced",
                        "audio": audio,
                        "continuation_start_s": cont_start_s, "continuation_end_s": cont_end_s,
                        "speech_start_s": (len(prefix)) / SAMPLE_RATE,
                        "pause_s": float(item["pause_s"]),
                    })
        elif item["kind"] == "complete":
            clip = trim_silence(libra_audio(item["id"], item["text"]))
            prefix = silence(PREPEND_SILENCE_S)
            audio = np.concatenate([prefix, clip, silence(APPEND_SILENCE_S)])
            speech_start_s = len(prefix) / SAMPLE_RATE
            fixtures.append({
                "id": item["id"], "kind": "complete", "audio": audio,
                "speech_start_s": speech_start_s,
                "speech_end_s": (len(prefix) + len(clip)) / SAMPLE_RATE,
                "category": item.get("category"),
            })
    manifest_path = USER_WAVS / "manifest.json"
    manifest = json.loads(manifest_path.read_text()).get("recordings", {}) if manifest_path.exists() else {}
    for path in sorted(USER_WAVS.glob("*.wav")):
        iid = f"user-{path.stem}"
        clip = trim_silence(np.asarray(S.read_wav16(path), dtype=np.float32))
        prefix = silence(PREPEND_SILENCE_S)
        audio = np.concatenate([prefix, clip, silence(APPEND_SILENCE_S)])
        fixtures.append({
            "id": iid, "kind": "complete", "audio": audio,
            "speech_start_s": len(prefix) / SAMPLE_RATE,
            "speech_end_s": (len(prefix) + len(clip)) / SAMPLE_RATE,
            "category": "user-recording", "text": manifest.get(path.stem, {}).get("text"),
        })
    check_dir = Path(os.getenv("LFM_TEST_WAVS", "/Users/santosh.rajan/repos/duplex-eval/lfm3-voice"))
    if check_dir.exists():
        for name in CHECK_TURN_NAMES:
            path = check_dir / f"{name}.wav"
            if not path.exists():
                continue
            clip = trim_silence(np.asarray(S.read_wav16(path), dtype=np.float32))
            prefix = silence(PREPEND_SILENCE_S)
            audio = np.concatenate([prefix, clip, silence(APPEND_SILENCE_S)])
            fixtures.append({
                "id": f"check-{name}", "kind": "complete", "audio": audio,
                "speech_start_s": len(prefix) / SAMPLE_RATE,
                "speech_end_s": (len(prefix) + len(clip)) / SAMPLE_RATE,
                "category": "check-turn-detector",
            })
    splice_info = None
    if spliced_items:
        ok = [meta for meta in spliced_items if not meta.get("skipped")]
        skipped = [meta for meta in spliced_items if meta.get("skipped")]
        stats = {}
        if ok:
            standalone = np.asarray([m["standalone_pre_s"] for m in ok])
            spliced_pre = np.asarray([m["spliced_pre_s"] for m in ok])
            stats = {
                "count": len(ok),
                "standalone_mean_s": float(np.mean(standalone)),
                "standalone_median_s": float(np.median(standalone)),
                "standalone_min_s": float(np.min(standalone)),
                "standalone_max_s": float(np.max(standalone)),
                "spliced_mean_s": float(np.mean(spliced_pre)),
                "spliced_median_s": float(np.median(spliced_pre)),
                "spliced_min_s": float(np.min(spliced_pre)),
                "spliced_max_s": float(np.max(spliced_pre)),
            }
        splice_info = {
            "stats": stats,
            "skipped_count": len(skipped),
            "skipped_ids": [m["id"] for m in skipped],
            "examples": [
                {k: m[k] for k in ("id", "pre", "cut_time_s", "spliced_pre_s", "standalone_pre_s")}
                for m in ok[:3]
            ],
        }
    return fixtures, splice_info


def last_loud_frame(audio: np.ndarray, start_s: float, end_s: float) -> float:
    start = int(round(start_s * SAMPLE_RATE)) // FRAME_SAMPLES
    end = min(int(round(end_s * SAMPLE_RATE)) // FRAME_SAMPLES, len(audio) // FRAME_SAMPLES)
    last = end - 1
    for i in range(end - 1, start - 1, -1):
        frame = audio[i * FRAME_SAMPLES:(i + 1) * FRAME_SAMPLES]
        if float(np.sqrt(np.mean(frame.astype(np.float64) ** 2))) > 0.012:
            last = i
            break
    return (last + 1) * FRAME_SAMPLES / SAMPLE_RATE


def replay(detector, classify, threshold: float, audio: np.ndarray, combo=None):
    td = TurnDetector(extra_checks=combo["extra_checks"] if combo else ())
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
                started = time.perf_counter()
                if combo is None:
                    label, score = detector.classify(samples)
                    finished = label == "complete" and score >= threshold
                    detail = {"score": round(float(score), 4), "label": label}
                else:
                    trailing_s = td.trailing * FRAME_SAMPLES / SAMPLE_RATE
                    label, score = combo["turn"].classify(samples)
                    turn_ok = label == "complete" and score >= 0.60
                    smart_score = None
                    if combo["mode"] == "and":
                        if turn_ok:
                            _, smart_score = combo["smart"].classify(samples)
                        finished = turn_ok and smart_score is not None and smart_score >= combo["smart_threshold"]
                    else:
                        if turn_ok:
                            finished = True
                        elif trailing_s + 1e-9 >= combo["late_s"]:
                            _, smart_score = combo["smart"].classify(samples)
                            finished = smart_score >= combo["smart_threshold"]
                        else:
                            finished = False
                    detail = {"trailing_s": round(trailing_s, 3),
                              "turn_score": round(float(score), 4), "turn_label": label,
                              "smart_score": None if smart_score is None else round(float(smart_score), 4)}
                inference_ms.append((time.perf_counter() - started) * 1000.0)
                checks.append({"time_s": (idx + 1) * FRAME_SAMPLES / SAMPLE_RATE,
                               "finished": bool(finished), **detail})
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


def evaluate(name: str, fixtures: list[dict], threshold_override=None) -> dict:
    combo = None
    if name == "turnsense":
        from lfm_voice.turnsense import TurnSense
        detector = TurnSense()
        threshold = 0.60
    elif name.startswith("smartturn-"):
        from lfm_voice.smartturn import SmartTurn
        variant = name.split("-", 1)[1]
        os.environ["LFM_SMARTTURN_VARIANT"] = variant
        detector = SmartTurn(variant=variant)
        threshold = detector.threshold
    elif name.startswith("combo-"):
        from lfm_voice.turnsense import TurnSense
        from lfm_voice.smartturn import SmartTurn
        base, _, tpart = name.partition(":")
        if base == "combo-and":
            mode, late_s, extra_checks = "and", None, ()
            smart_threshold = 0.5
        elif base.startswith("combo-or-late"):
            mode = "or_late"
            late_s = 1.2 if "1200" in base else 0.8
            extra_checks = (int(round(late_s / 0.02)),)
            smart_threshold = float(tpart) if tpart else 0.9
        else:
            raise ValueError(f"unknown combo model {name!r}")
        if threshold_override is not None and mode == "or_late":
            smart_threshold = threshold_override
        detector = None
        threshold = smart_threshold
        combo = {
            "mode": mode, "late_s": late_s, "extra_checks": extra_checks,
            "smart_threshold": smart_threshold,
            "turn": TurnSense(), "smart": SmartTurn(variant="fp32"),
        }
    else:
        raise ValueError(f"unknown model {name!r}")
    if threshold_override is not None and combo is None:
        threshold = threshold_override
    results = []
    for fixture in fixtures:
        run = replay(detector, detector.classify if detector else None, threshold, fixture["audio"], combo=combo)
        row = {"id": fixture["id"], "kind": fixture["kind"],
               "incomplete_set": fixture.get("incomplete_set"), **run}
        if fixture["kind"] == "incomplete":
            ft = run["finish_time_s"]
            row["premature"] = ft is not None and ft < fixture["continuation_start_s"]
            row["finished_before_cont_end"] = ft is not None and ft < fixture["continuation_end_s"]
            row["continuation_start_s"] = fixture["continuation_start_s"]
        else:
            end_speech = last_loud_frame(fixture["audio"], fixture["speech_start_s"], fixture["speech_end_s"])
            ft = run["finish_time_s"]
            row["latency_s"] = None if ft is None else ft - end_speech
            row["timeout"] = ft is None
            row["category"] = fixture.get("category")
        results.append(row)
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
    summary = {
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
    return {"summary": summary, "items": results}


def fmt(value, digits=2, suffix=""):
    return "n/a" if value is None else f"{value:.{digits}f}{suffix}"


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--models", default="turnsense,smartturn-int8,smartturn-fp32",
                    help="comma-separated: turnsense, smartturn-int8, smartturn-fp32")
    ap.add_argument("--threshold", type=float, default=None, help="override classifier threshold")
    ap.add_argument("--incomplete-set", choices=("standalone", "spliced", "both"), default="both")
    ap.add_argument("--json", type=Path, default=None)
    args = ap.parse_args(argv)
    fixtures, splice_info = build_fixtures(args.incomplete_set)
    print(f"fixtures: {len(fixtures)} items "
          f"({sum(f['kind'] == 'incomplete' for f in fixtures)} incomplete, "
          f"{sum(f['kind'] == 'complete' for f in fixtures)} complete)", flush=True)
    if splice_info:
        st = splice_info["stats"]
        print(f"spliced: {st.get('count', 0)} items, skipped={splice_info['skipped_count']}"
              + (f" ({', '.join(splice_info['skipped_ids'])})" if splice_info["skipped_ids"] else ""), flush=True)
        if st:
            print(f"  pre-segment durations: standalone mean={st['standalone_mean_s']:.3f}s "
                  f"median={st['standalone_median_s']:.3f}s range={st['standalone_min_s']:.3f}-"
                  f"{st['standalone_max_s']:.3f}s; spliced mean={st['spliced_mean_s']:.3f}s "
                  f"median={st['spliced_median_s']:.3f}s range={st['spliced_min_s']:.3f}-"
                  f"{st['spliced_max_s']:.3f}s", flush=True)
        for example in splice_info["examples"]:
            print(f"  cut example {example['id']}: {example['pre']!r} cut={example['cut_time_s']:.3f}s "
                  f"spliced_pre={example['spliced_pre_s']:.3f}s "
                  f"standalone_pre={example['standalone_pre_s']:.3f}s", flush=True)
    outputs = []
    for name in [m.strip() for m in args.models.split(",") if m.strip()]:
        started = time.perf_counter()
        result = evaluate(name, fixtures, args.threshold)
        outputs.append(result)
        s = result["summary"]
        set_text = " ".join(
            f"{set_name}={v['premature_count']}/{v['count']} ({100 * v['premature_rate']:.1f}%)"
            for set_name, v in s["sets"].items()
        )
        print(f"\n{name}: threshold={s['threshold']:.2f} {set_text} "
              f"latency_median={fmt(s['latency_median_s'], 3, 's')} "
              f"latency_p90={fmt(s['latency_p90_s'], 3, 's')} "
              f"latency_mean={fmt(s['latency_mean_s'], 3, 's')} "
              f"complete_fallback={s['complete_fallback_count']}/{s['complete']} "
              f"({100 * s['complete_fallback_rate']:.1f}%) "
              f"inference_median={fmt(s['inference_median_ms'], 1, 'ms')} "
              f"p90={fmt(s['inference_p90_ms'], 1, 'ms')} ({time.perf_counter() - started:.1f}s)", flush=True)
        for set_name, v in s["sets"].items():
            if v["premature_ids"]:
                print(f"  {set_name} premature:", ", ".join(v["premature_ids"]), flush=True)
        if s["complete_fallback_ids"]:
            print("  complete fallback:", ", ".join(s["complete_fallback_ids"]), flush=True)
        if s["timeout_ids"]:
            print("  timeout:", ", ".join(s["timeout_ids"]), flush=True)
        late = [r for r in result["items"] if r["kind"] == "complete" and r["latency_s"] is not None and r["latency_s"] > 0.8]
        if late:
            print("  latency > 0.8s: " + ", ".join(f"{r['id']}={r['latency_s']:.2f}s" for r in late), flush=True)
    print("\nmodel                 standalone premature   spliced premature   latency med / p90 / mean    complete fallback  inference med / p90")
    for result in outputs:
        s = result["summary"]
        def pcell(set_name):
            v = s["sets"].get(set_name)
            if not v:
                return "n/a"
            return f"{100 * v['premature_rate']:5.1f}% ({v['premature_count']:2}/{v['count']})"

        print(f"{s['model']:20} {pcell('standalone'):21} {pcell('spliced'):18} "
              f"{fmt(s['latency_median_s'], 3)} / {fmt(s['latency_p90_s'], 3)} / {fmt(s['latency_mean_s'], 3)} s     "
              f"{100 * s['complete_fallback_rate']:5.1f}% ({s['complete_fallback_count']:2}/{s['complete']})  "
              f"{fmt(s['inference_median_ms'], 1)} / {fmt(s['inference_p90_ms'], 1)} ms")
    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(outputs, indent=2) + "\n")
        print(f"wrote {args.json}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
