"""Pre-generate the Libra-TTS speech-input cache used by `evals.run --synth libra`.

Run from the Prime repository root with the nexus-wake training project (which has
the libra-tts package and MLX backend):

    uv run --project ~/repos/nexus-wake/training python lfm-voice/evals/libra_synth.py

Synthesizes every spoken input the evaluation suites need (suite item texts and
transcripts, interruption lines, resume/"Yes." lines, probes and the soak line)
into the gitignored `evals/out/libra/<key>.wav` (16 kHz mono) plus `index.json`.
Voices rotate deterministically across Libra's 8 fixed voices by item id; style
is neutral (normal pace) except suite 13 tones mapped to the closest Libra style.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import sys
import time
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import synth as S  # noqa: E402

SUITES_DIR = HERE / "suites"
NOISE_KINDS = {"silence", "noise_burst", "cough", "laugh", "door", "keyboard"}
UNRELATED = [
    "What is two plus two?",
    "What is the capital of France?",
    "What color is the sky?",
]


def collect_jobs() -> list[dict]:
    jobs: list[dict] = []

    def add(item_id, text, tone=None):
        if text:
            jobs.append({"id": str(item_id), "text": text, "tone": tone})

    for path in sorted(SUITES_DIR.glob("*.json")):
        suite = json.loads(path.read_text())
        number = suite.get("number")
        suite_prompt = suite.get("prompt")
        for item in suite.get("items", []):
            iid = item.get("id")
            kind = str(item.get("kind") or "speech")
            if kind.replace("-", "_") in NOISE_KINDS:
                continue
            if number == 17:
                if kind == "incomplete":
                    pre, cont = item.get("pre") or "", item.get("continuation") or ""
                    add(iid, pre)
                    add(iid, cont)
                    add(iid, f"{pre} {cont}")
                else:
                    add(iid, item.get("text") or "")
                continue
            if number == 12 or kind.startswith("I"):
                prompt = item.get("prompt") or suite_prompt or "Tell me about clouds."
                add(f"{iid}:base", prompt)
                if kind != "I6" and not item.get("noise"):
                    add(f"{iid}:int", item.get("interrupt") or "")
                if kind == "I4":
                    add(f"{iid}:yes", "Yes.")
                if kind == "I8":
                    add(f"{iid}:resume", item.get("resume_text", "Go on."))
                if kind == "I9":
                    add(f"{iid}:int2", item.get("interrupt2", "How old is it?"))
                    add(f"{iid}:resume", "Go on.")
                if kind == "I10":
                    for i, text in enumerate(UNRELATED, 3):
                        add(f"{iid}:unrelated{i}", text)
                    add(f"{iid}:resume", item.get("resume_text", "Continue."))
                if kind == "I7":
                    add(f"{iid}:side", item.get("side_text", "Tell me a quick joke."))
                    add(f"{iid}:weather", "What's the weather?")
                    add(f"{iid}:never", "Never mind.")
                continue
            if item.get("conversation") is not None or item.get("turns") is not None:
                for turn in item.get("conversation") or item.get("turns") or []:
                    tid = turn.get("id") or iid
                    add(tid, turn.get("transcript") or turn.get("text") or "", turn.get("tone"))
                continue
            add(iid, item.get("transcript") or item.get("text") or "", item.get("tone"))
    add("probe", "Hi there.")
    add("soak", "Tell me a joke.")
    return jobs


def resample_to_16k(audio: np.ndarray, sr: int) -> np.ndarray:
    if sr == S.SAMPLE_RATE:
        return np.asarray(audio, dtype=np.float32)
    from scipy.signal import resample_poly

    g = math.gcd(sr, S.SAMPLE_RATE)
    y = resample_poly(audio, S.SAMPLE_RATE // g, sr // g)
    return np.asarray(y, dtype=np.float32)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--model", default=os.environ.get(
        "LIBRA_TTS_MODEL", str(Path.home() / "model-weights" / "Libra-TTS")))
    ap.add_argument("--force", action="store_true", help="re-synthesize entries that already exist")
    args = ap.parse_args(argv)

    S.LIBRA_CACHE.mkdir(parents=True, exist_ok=True)
    index_path = S.LIBRA_CACHE / "index.json"
    index = json.loads(index_path.read_text()) if index_path.exists() else {}
    entries: dict = index.get("entries", {})

    grouped: dict[str, dict] = {}
    for job in collect_jobs():
        spec = S.libra_spec({"id": job["id"], "text": job["text"], "tone": job.get("tone")})
        key = spec["key"]
        if key not in grouped:
            grouped[key] = {**spec, "item_ids": []}
        grouped[key]["item_ids"].append(job["id"])

    missing = [k for k, spec in sorted(grouped.items())
               if args.force or not (S.LIBRA_CACHE / f"{k}.wav").exists()]
    print(f"Libra cache: {len(grouped)} unique speech inputs, {len(grouped) - len(missing)} existing, "
          f"{len(missing)} to synthesize", flush=True)

    tts = None
    if missing:
        from libra_tts import LibraTTS

        t0 = time.perf_counter()
        tts = LibraTTS(model=args.model, backend="mlx")
        print(f"Loaded Libra-TTS MLX ({tts.sample_rate} Hz, voices={', '.join(tts.voices)}) "
              f"in {time.perf_counter() - t0:.1f}s", flush=True)

    for n, key in enumerate(missing, 1):
        spec = grouped[key]
        wav_path = S.LIBRA_CACHE / f"{key}.wav"
        t0 = time.perf_counter()
        audio = tts.synthesize(
            spec["text"],
            voice=spec["voice"],
            lang="en",
            style=spec["style"],
            pace=spec["pace"],
            seed=spec["seed"],
            gap=0.05,
        )
        audio = resample_to_16k(np.asarray(audio, dtype=np.float32), tts.sample_rate)
        audio = np.clip(audio, -1.0, 1.0).astype(np.float32)
        S.write_wav16(wav_path, audio)
        entries[key] = {
            "wav": f"{key}.wav",
            "text": spec["text"],
            "voice": spec["voice"],
            "style": spec["style"] or "neutral",
            "pace": spec["pace"] or "normal",
            "seed": spec["seed"],
            "duration_s": round(len(audio) / S.SAMPLE_RATE, 3),
            "sample_rate": S.SAMPLE_RATE,
        }
        print(f"[{n}/{len(missing)}] {key} voice={spec['voice']} style={spec['style'] or 'neutral'} "
              f"{len(audio)/S.SAMPLE_RATE:.2f}s ({time.perf_counter()-t0:.1f}s) {spec['text'][:60]!r}",
              flush=True)

    for key, spec in grouped.items():
        entry = entries.setdefault(key, {})
        entry.update({
            "wav": f"{key}.wav",
            "text": spec["text"],
            "voice": spec["voice"],
            "style": spec["style"] or "neutral",
            "pace": spec["pace"] or "normal",
            "seed": spec["seed"],
            "item_ids": sorted(spec["item_ids"]),
        })
        if "duration_s" not in entry:
            x = S.read_wav16(S.LIBRA_CACHE / entry["wav"])
            entry["duration_s"] = round(len(x) / S.SAMPLE_RATE, 3)
            entry["sample_rate"] = S.SAMPLE_RATE

    # Drop stale entries no longer referenced by any suite.
    for key in list(entries):
        if key not in grouped:
            entries.pop(key)
            (S.LIBRA_CACHE / f"{key}.wav").unlink(missing_ok=True)

    voice_counts: dict[str, int] = {}
    style_counts: dict[str, int] = {}
    total_bytes = 0
    total_duration = 0.0
    for entry in entries.values():
        voice_counts[entry["voice"]] = voice_counts.get(entry["voice"], 0) + 1
        style = entry.get("style") or "neutral"
        style_counts[style] = style_counts.get(style, 0) + 1
        total_duration += float(entry.get("duration_s") or 0.0)
        p = S.LIBRA_CACHE / entry["wav"]
        if p.exists():
            total_bytes += p.stat().st_size

    index = {
        "model": args.model,
        "backend": "mlx",
        "sample_rate": S.SAMPLE_RATE,
        "voices": list(S.LIBRA_VOICES),
        "tone_styles": S.LIBRA_TONE_STYLES,
        "default_style": "neutral",
        "pace": "normal",
        "seed": S.LIBRA_SEED,
        "generated": time.strftime("%Y-%m-%dT%H:%M:%S"),
        "count": len(entries),
        "voice_counts": dict(sorted(voice_counts.items())),
        "style_counts": dict(sorted(style_counts.items())),
        "total_duration_s": round(total_duration, 2),
        "total_bytes": total_bytes,
        "entries": dict(sorted(entries.items())),
    }
    index_path.write_text(json.dumps(index, indent=2, ensure_ascii=False) + "\n")
    print(f"WROTE {index_path} ({len(entries)} entries, {total_bytes/1e6:.1f} MB, "
          f"{total_duration:.1f}s audio)", flush=True)
    print("voices:", ", ".join(f"{v}={c}" for v, c in sorted(voice_counts.items())), flush=True)
    print("styles:", ", ".join(f"{v}={c}" for v, c in sorted(style_counts.items())), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
