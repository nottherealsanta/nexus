"""Record the user's voice for the Manager voice evaluation (plan 86 step 6).

From lfm-voice/:
    uv run python -m evals.record
    uv run python -m evals.record --dry-run
    uv run python -m evals.record --test-record 1 --out-dir /tmp/record-test

Shows one prompt at a time, records 16 kHz mono from the default microphone,
and saves `user_wavs/<prompt-id>.wav` plus `user_wavs/manifest.json`. The
recordings are the user's voice and are gitignored; never commit them.
"""
from __future__ import annotations

import argparse
import json
import select
import sys
import time
import wave
from collections import Counter
from datetime import datetime
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
PROMPTS_PATH = HERE / "record_prompts.json"
SUITES_DIR = HERE / "suites"
USER_WAVS = HERE / "user_wavs"
SAMPLE_RATE = 16000
CHANNELS = 1


def _suite_index() -> dict[str, dict]:
    """Map every suite item id to its suite name, file and item dict."""
    index: dict[str, dict] = {}
    for path in sorted(SUITES_DIR.glob("*.json")):
        data = json.loads(path.read_text())
        for item in data.get("items", []):
            item_id = item.get("id")
            if item_id:
                index[item_id] = {"suite": data.get("name"), "file": path.name, "item": item}
    return index


def load_prompts() -> list[dict]:
    data = json.loads(PROMPTS_PATH.read_text())
    return data.get("prompts", [])


def validate_prompts(prompts: list[dict]) -> list[str]:
    index = _suite_index()
    errors: list[str] = []
    seen: set[str] = set()
    for prompt in prompts:
        pid = prompt.get("id")
        if not pid:
            errors.append(f"prompt missing id: {prompt!r}")
            continue
        if pid in seen:
            errors.append(f"duplicate prompt id {pid}")
        seen.add(pid)
        entry = index.get(pid)
        if entry is None:
            errors.append(f"{pid}: id not found in evals/suites/")
            continue
        item = entry["item"]
        suite = prompt.get("suite")
        if suite != entry["suite"]:
            errors.append(f"{pid}: suite {suite!r} != {entry['suite']!r} ({entry['file']})")
        if entry["suite"] == "interruptions":
            expected_text = item.get("interrupt") or ""
        else:
            expected_text = item.get("transcript") or item.get("text") or ""
        if (prompt.get("text") or "") != expected_text:
            errors.append(f"{pid}: text {prompt.get('text')!r} != suite text {expected_text!r}")
        if entry["suite"] == "tone" and prompt.get("tone") != item.get("tone"):
            errors.append(f"{pid}: tone {prompt.get('tone')!r} != suite tone {item.get('tone')!r}")
    return errors


def write_wav16(path: Path, audio: np.ndarray, sr: int = SAMPLE_RATE) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    pcm = (np.clip(audio, -1.0, 1.0) * 32767.0).astype("<i2").tobytes()
    with wave.open(str(path), "wb") as w:
        w.setnchannels(CHANNELS)
        w.setsampwidth(2)
        w.setframerate(sr)
        w.writeframes(pcm)


def _input_stream(device=None):
    import sounddevice as sd

    return sd.InputStream(
        samplerate=SAMPLE_RATE, channels=CHANNELS, dtype="float32", device=device
    )


def record_seconds(seconds: float, device=None) -> np.ndarray:
    """Record `seconds` of 16 kHz mono audio from the default microphone."""
    frames = int(round(seconds * SAMPLE_RATE))
    chunks: list[np.ndarray] = []
    with _input_stream(device) as stream:
        stream.start()
        remaining = frames
        block = int(SAMPLE_RATE * 0.05)
        while remaining > 0:
            data, _overflow = stream.read(min(block, remaining))
            chunks.append(data[:, 0].astype(np.float32, copy=True))
            remaining -= len(data)
        stream.stop()
    audio = np.concatenate(chunks) if chunks else np.zeros(0, dtype=np.float32)
    return audio[:frames]


def record_interactive(device=None, auto_silence: bool = True,
                       silence_seconds: float = 1.5, speech_rms: float = 0.01) -> np.ndarray:
    """Record until Enter is pressed, or stop after a sustained silence."""
    chunks: list[np.ndarray] = []
    total_s = 0.0
    speech_seen = False
    silent_s = 0.0
    block = int(SAMPLE_RATE * 0.05)
    with _input_stream(device) as stream:
        stream.start()
        try:
            while True:
                data, _overflow = stream.read(block)
                x = data[:, 0].astype(np.float32, copy=True)
                chunks.append(x)
                dur = len(x) / SAMPLE_RATE
                total_s += dur
                rms = float(np.sqrt(np.mean(x * x))) if len(x) else 0.0
                if rms > speech_rms:
                    speech_seen = True
                    silent_s = 0.0
                elif speech_seen:
                    silent_s += dur
                if auto_silence and speech_seen and silent_s >= silence_seconds and total_s > 0.4:
                    print("  (silence detected - stopped)", flush=True)
                    break
                if select.select([sys.stdin], [], [], 0)[0]:
                    sys.stdin.readline()
                    break
        finally:
            stream.stop()
    return np.concatenate(chunks) if chunks else np.zeros(0, dtype=np.float32)


def _now() -> str:
    return datetime.now().isoformat(timespec="seconds")


class Manifest:
    def __init__(self, out_dir: Path):
        self.out_dir = out_dir
        self.path = out_dir / "manifest.json"
        self.data = {
            "sample_rate": SAMPLE_RATE,
            "channels": CHANNELS,
            "prompts_file": "evals/record_prompts.json",
            "updated_at": _now(),
            "recordings": {},
        }
        if self.path.exists():
            try:
                loaded = json.loads(self.path.read_text())
                if isinstance(loaded, dict) and isinstance(loaded.get("recordings"), dict):
                    self.data = loaded
            except (json.JSONDecodeError, OSError):
                pass

    def save(self) -> None:
        self.out_dir.mkdir(parents=True, exist_ok=True)
        self.data["sample_rate"] = SAMPLE_RATE
        self.data["channels"] = CHANNELS
        self.data["prompts_file"] = "evals/record_prompts.json"
        self.data["updated_at"] = _now()
        self.path.write_text(json.dumps(self.data, indent=2, ensure_ascii=False) + "\n")

    def record(self, prompt: dict, wav_path: Path, duration_s: float) -> None:
        entry = {
            "suite": prompt.get("suite"),
            "category": prompt.get("category"),
            "text": prompt.get("text"),
            "file": wav_path.relative_to(self.out_dir).as_posix(),
            "duration_s": round(duration_s, 3),
            "recorded_at": _now(),
        }
        if prompt.get("tone"):
            entry["tone"] = prompt["tone"]
        if prompt.get("kind"):
            entry["kind"] = prompt["kind"]
        self.data.setdefault("recordings", {})[prompt["id"]] = entry


def dry_run(prompts: list[dict]) -> int:
    errors = validate_prompts(prompts)
    index = _suite_index()
    for n, prompt in enumerate(prompts, 1):
        pid = prompt["id"]
        entry = index.get(pid)
        where = f"{prompt.get('suite')}/{pid}" + (f" [{entry['file']}]" if entry else "")
        tone = f" (tone: {prompt['tone']})" if prompt.get("tone") else ""
        print(f"{n:3d}. {where}{tone}: {prompt.get('text')}")
    counts = Counter(p.get("category") for p in prompts)
    print(f"\n{len(prompts)} prompts: " + ", ".join(f"{k}={v}" for k, v in counts.items()))
    if errors:
        print(f"\nVALIDATION FAILED ({len(errors)} errors):", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1
    print(f"OK: all {len(prompts)} prompt ids and texts match evals/suites/")
    return 0


def interactive(prompts: list[dict], out_dir: Path, device=None,
                auto_silence: bool = True) -> int:
    out_dir.mkdir(parents=True, exist_ok=True)
    manifest = Manifest(out_dir)
    manifest.save()
    total = len(prompts)
    recorded = skipped = 0
    print(f"Recording {total} prompts to {out_dir} ({SAMPLE_RATE} Hz mono).")
    print("Enter records/stops, r redoes, s skips, q quits. Already recorded prompts are skipped.\n")
    for n, prompt in enumerate(prompts, 1):
        pid = prompt["id"]
        wav_path = out_dir / f"{pid}.wav"
        if wav_path.exists():
            print(f"[{n}/{total}] {pid}: already recorded, skipping")
            skipped += 1
            continue
        header = f"[{n}/{total}] {prompt.get('suite')}/{pid}"
        if prompt.get("tone"):
            header += f"  (tone: {prompt['tone'].upper()})"
        print("\n" + header)
        print(f'  "{prompt.get("text")}"')
        if prompt.get("tone"):
            print(f"  Act out this tone: {prompt['tone']}")
        if prompt.get("category") == "interruption":
            print("  Say this as an interruption line, naturally.")
        while True:
            try:
                choice = input("Enter=record  s=skip  q=quit > ").strip().lower()
            except EOFError:
                choice = "q"
            if choice in ("q", "quit"):
                manifest.save()
                print(f"\nStopped. Recorded {recorded}, skipped {skipped}, {total - recorded - skipped} remaining.")
                return 0
            if choice in ("s", "skip"):
                skipped += 1
                break
            if choice and choice not in ("r", "redo", ""):
                print("  Unrecognised choice; press Enter, s or q.")
                continue
            print("  Recording... press Enter to stop (or pause to auto-stop).", flush=True)
            try:
                audio = record_interactive(device=device, auto_silence=auto_silence)
            except Exception as exc:
                print(f"  Recording failed: {type(exc).__name__}: {exc}")
                print("  Check microphone permissions and `sounddevice.query_devices(kind='input')`.")
                return 1
            elapsed = len(audio) / SAMPLE_RATE
            peak = float(np.max(np.abs(audio))) if len(audio) else 0.0
            if elapsed < 0.15:
                print(f"  Too short ({elapsed:.2f} s), nothing saved.")
                continue
            write_wav16(wav_path, audio)
            manifest.record(prompt, wav_path, elapsed)
            manifest.save()
            recorded += 1
            print(f"  Saved {wav_path.name}: {elapsed:.2f} s, peak {peak:.3f}")
            if peak < 0.005:
                print("  Warning: very quiet recording; check the microphone.")
            try:
                after = input("Enter=next  r=redo  s=skip  q=quit > ").strip().lower()
            except EOFError:
                after = ""
            if after in ("q", "quit"):
                manifest.save()
                print(f"\nStopped. Recorded {recorded}, skipped {skipped}, {total - recorded - skipped} remaining.")
                return 0
            if after in ("r", "redo"):
                continue
            if after in ("s", "skip"):
                skipped += 1
            break
    manifest.save()
    print(f"\nDone. Recorded {recorded}, skipped {skipped}. Manifest: {manifest.path}")
    return 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description="Record the user's voice for the Manager voice evals")
    ap.add_argument("--dry-run", action="store_true",
                    help="list prompts and check every id/text exists in evals/suites/")
    ap.add_argument("--out-dir", default=str(USER_WAVS),
                    help=f"output directory (default {USER_WAVS})")
    ap.add_argument("--device", default=None, help="sounddevice input device index or name")
    ap.add_argument("--no-auto-silence", action="store_true",
                    help="do not auto-stop after a sustained silence (Enter only)")
    ap.add_argument("--test-record", type=float, default=0.0, metavar="SECONDS",
                    help="record SECONDS non-interactively to <out-dir>/__test__.wav and exit")
    args = ap.parse_args(argv)

    prompts = load_prompts()
    if args.dry_run:
        return dry_run(prompts)

    out_dir = Path(args.out_dir).expanduser()
    if args.test_record > 0:
        devices = None
        try:
            import sounddevice as sd
            devices = sd.query_devices(kind="input")
        except Exception as exc:
            print(f"No input device available: {type(exc).__name__}: {exc}", file=sys.stderr)
            return 1
        print(f"Input device: {devices['name']} (index {devices['index']})")
        try:
            audio = record_seconds(args.test_record, device=args.device)
        except Exception as exc:
            print(f"Recording failed: {type(exc).__name__}: {exc}", file=sys.stderr)
            return 1
        path = out_dir / "__test__.wav"
        write_wav16(path, audio)
        with wave.open(str(path)) as w:
            sr, ch, frames, width = w.getframerate(), w.getnchannels(), w.getnframes(), w.getsampwidth()
        peak = float(np.max(np.abs(audio))) if len(audio) else 0.0
        rms = float(np.sqrt(np.mean(audio * audio))) if len(audio) else 0.0
        print(f"Wrote {path}: {sr} Hz, {ch} channel, {width * 8}-bit, {frames} frames "
              f"({frames / sr:.2f} s), peak {peak:.3f}, rms {rms:.4f}")
        return 0

    errors = validate_prompts(prompts)
    if errors:
        print(f"Prompt validation failed ({len(errors)} errors):", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1
    try:
        return interactive(prompts, out_dir, device=args.device,
                           auto_silence=not args.no_auto_silence)
    except KeyboardInterrupt:
        print("\nInterrupted.")
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
