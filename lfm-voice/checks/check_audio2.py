"""42-item Manager voice test set through the Audio 2 pipeline (LFM_MODEL=audio2).

Run from lfm-voice:
  uv run python checks/check_audio2.py [--cohere sequential|parallel] [--json reports/audio2-42.json]

Loads the real models in-process and calls VoiceModel.reply for each item, exactly like
the experiments/text_pipeline harness; `--cohere` chooses Cohere before pass 1 (the
default) or concurrently for comparison.
"""
import argparse
import hashlib
import json
import os
import statistics
import subprocess
import sys
import threading
import time
import wave
from pathlib import Path
from threading import Event

import psutil

os.environ["LFM_MODEL"] = "audio2"
os.environ.setdefault("HF_HUB_OFFLINE", "1")
os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[0]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "experiments" / "text_pipeline"))

import numpy as np  # noqa: E402

from lfm_voice import audio2_pipeline  # noqa: E402
from lfm_voice.server import VoiceModel  # noqa: E402
from testset import (  # noqa: E402
    DELEGATE_ANSWER,
    DIGEST,
    TEST_SET,
    WARMUP_CHAT_ID,
    WARMUP_TOOL_ID,
)

WAVS = ROOT / "experiments" / "text_pipeline" / "out" / "wavs"


def load_wav(path: Path) -> np.ndarray:
    with wave.open(str(path)) as wav:
        assert wav.getframerate() == 16000 and wav.getnchannels() == 1 and wav.getsampwidth() == 2, path
        return np.frombuffer(wav.readframes(wav.getnframes()), dtype="<i2").astype(np.float32) / 32768


def synth_one(item: dict) -> Path:
    WAVS.mkdir(parents=True, exist_ok=True)
    tag = hashlib.sha1(item["text"].encode()).hexdigest()[:8]
    path = WAVS / f"{item['id']}-{item['voice']}-{tag}.wav"
    if not path.exists():
        subprocess.run(
            ["say", "-v", item["voice"], "-o", str(path), "--data-format=LEI16@16000", item["text"]],
            check=True,
        )
    return path


def prepare_audio() -> dict[str, np.ndarray]:
    audio = {}
    wav_dir = ROOT / "checks" / "wavs"
    for item in TEST_SET:
        if item["category"] == "existing":
            audio[item["id"]] = load_wav(wav_dir / item["wav"])
        else:
            audio[item["id"]] = load_wav(synth_one(item))
    return audio


def percentile(values: list[float], p: float) -> float:
    ordered = sorted(values)
    if not ordered:
        return 0.0
    return ordered[min(len(ordered) - 1, int(round(p * (len(ordered) - 1))))]


def med(values: list[float]):
    values = [v for v in values if v is not None]
    return statistics.median(values) if values else None


class PeakRSS:
    def __init__(self):
        self.peak = 0
        self._stop = threading.Event()
        self._thread = None

    def start(self):
        proc = psutil.Process()

        def poll():
            while not self._stop.is_set():
                try:
                    rss = proc.memory_info().rss
                    for child in proc.children(recursive=True):
                        try:
                            rss += child.memory_info().rss
                        except psutil.Error:
                            pass
                    self.peak = max(self.peak, rss)
                except psutil.Error:
                    pass
                self._stop.wait(0.05)

        self._thread = threading.Thread(target=poll, daemon=True)
        self._thread.start()

    def stop(self) -> float:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=2)
        return self.peak / 1e6


def run_item(engine: VoiceModel, audio: np.ndarray, item: dict) -> dict:
    events = []
    first = [None]
    t0 = time.perf_counter()

    def emit(value):
        if isinstance(value, bytes):
            if first[0] is None:
                first[0] = (time.perf_counter() - t0) * 1000
        else:
            events.append(value)

    delegates = []

    def delegate(heard):
        delegates.append(heard)
        return DELEGATE_ANSWER

    answer = engine.reply(audio, [], Event(), emit, delegate=delegate, digest=DIGEST, pending=item.get("pending", 0))
    if any(ev.get("type") == "tool" and ev.get("name") == "status_update" for ev in events):
        route = "status_update"
    elif delegates:
        route = "ask_manager"
    else:
        route = "local"
    return {
        "id": item["id"],
        "utterance": item.get("utterance") or item.get("text"),
        "category": item["category"],
        "pending": item.get("pending", 0),
        "expected": item["expected"],
        "route": route,
        "correct": route == item["expected"],
        "answer": answer or "",
        "delegated": delegates,
        "first_audio_ms": first[0],
        "total_ms": (time.perf_counter() - t0) * 1000,
        "events": events,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--cohere", choices=["sequential", "parallel"], default="sequential",
                        help="Cohere before pass 1 (default) or concurrently")
    parser.add_argument("--json", help="write the rows and summary to this path")
    args = parser.parse_args()
    parallel = args.cohere == "parallel"
    audio2_pipeline.PARALLEL_COHERE = parallel
    tracker = PeakRSS()
    tracker.start()
    engine = VoiceModel()
    audio_by_id = prepare_audio()
    item_by_id = {item["id"]: item for item in TEST_SET}
    name = "A2p" if parallel else "A2"
    # Warm-ups: cold chat, chat, tool (same as the experiment harness).
    run_item(engine, audio_by_id[WARMUP_CHAT_ID], item_by_id[WARMUP_CHAT_ID])
    run_item(engine, audio_by_id[WARMUP_CHAT_ID], item_by_id[WARMUP_CHAT_ID])
    run_item(engine, audio_by_id[WARMUP_TOOL_ID], item_by_id[WARMUP_TOOL_ID])
    rows = []
    for index, item in enumerate(TEST_SET):
        result = run_item(engine, audio_by_id[item["id"]], item)
        rows.append(result)
        latency = result["first_audio_ms"]
        latency_label = f"{latency:.0f}ms" if latency is not None else "no audio"
        print(
            f"[{name}] {index + 1:02d}/{len(TEST_SET)} {item['id']:<24} "
            f"want={item['expected']:<13} got={result['route']:<13} "
            f"first={latency_label}{' OK' if result['correct'] else ' MISS'}",
            flush=True,
        )
    peak_rss = tracker.stop()
    correct = sum(r["correct"] for r in rows)
    missed = sum(r["expected"] != "local" and r["route"] == "local" for r in rows)
    false_actions = sum(r["expected"] == "local" and r["route"] != "local" for r in rows)
    lat = [r["first_audio_ms"] for r in rows if r["first_audio_ms"] is not None]
    summary = {
        "name": name,
        "parallel": parallel,
        "correct": correct,
        "total": len(rows),
        "missed": missed,
        "false_actions": false_actions,
        "first_audio_median_ms": med(lat),
        "first_audio_p90_ms": percentile(lat, 0.9),
        "peak_rss_mb": peak_rss,
    }
    print(json.dumps(summary, indent=2), flush=True)
    if args.json:
        out = Path(args.json)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps({**summary, "rows": rows}, indent=2))
        print(f"WROTE {out}", flush=True)
    if missed or false_actions or correct != len(rows):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
