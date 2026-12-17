"""Build the blind listening pack (plan 86): 20 paired T/A2 clips.

Run from lfm-voice/:
    uv run python -m evals.listening

Writes evals/out/listening/ (gitignored): per-pair input.wav, X.wav, Y.wav,
score_sheet.md for the user and key.json mapping X/Y to modes. Both modes see
the same preceding conversation and the same input audio; the X/Y assignment
is randomized independently per pair.
"""
from __future__ import annotations

import json
import random
import shutil
import time
import wave
from pathlib import Path
from types import SimpleNamespace

import numpy as np

from . import run as R
from .client import SimClient

OUT = R.OUT / "listening"
CACHE = OUT / "_cache"
SUITES = {p.stem: json.loads(p.read_text())
          for p in sorted(R.SUITES_DIR.glob("*.json"))}


def _item(suite: str, item_id: str) -> dict:
    for it in SUITES[suite].get("items", []):
        if it.get("id") == item_id:
            return dict(it)
    raise KeyError(item_id)


def _chat(item_id):
    return {"kind": "turn", "category": "chat", "item": _item("01-chat", item_id)}


def _knowledge(item_id):
    return {"kind": "turn", "category": "knowledge", "item": _item("02-knowledge", item_id)}


def _status(item_id):
    it = _item("08-status", item_id)
    return {"kind": "status", "category": "status", "item": it}


def _tone(item_id):
    it = _item("13-tone", item_id)
    return {"kind": "tone", "category": "tone", "item": it}


def _manager(item_id, reply):
    it = _item("04-projects" if item_id.startswith("proj-") else "05-sessions", item_id)
    it["delegate_reply"] = reply
    return {"kind": "delegate", "category": "manager", "item": it}


def _interrupt(base_prompt, side_text, cut_s=2.5):
    return {"kind": "interrupt", "category": "story+interruption",
            "base_prompt": base_prompt, "side_text": side_text, "cut_s": cut_s}


SCENARIOS = [
    ("chat-01-greeting", _chat("chat-hi")),
    ("chat-02-how-are-you", _chat("chat-hello-how")),
    ("chat-03-joke", _chat("chat-joke")),
    ("chat-04-thanks", _chat("chat-thanks")),
    ("chat-05-goodbye", _chat("chat-bye")),
    ("knowledge-01-japan", _knowledge("kn-japan")),
    ("knowledge-02-math", _knowledge("kn-math")),
    ("knowledge-03-boil", _knowledge("kn-boil")),
    ("knowledge-04-spelling", _knowledge("kn-spell-necessary")),
    ("knowledge-05-miles", _knowledge("kn-miles")),
    ("story-01-lighthouse-side-resume", _interrupt(
        "Tell me a long story about a lighthouse.",
        "wait, what's a lighthouse keeper called?", 2.5)),
    ("story-02-moon-side-resume", _interrupt(
        "Tell me a long story about a voyage to the moon.",
        "how far is the moon from Earth?", 2.5)),
    ("story-03-dog-side-resume", _interrupt(
        "Tell me a long story about a lost dog finding its way home.",
        "how old is a puppy when it leaves its mother?", 2.5)),
    ("manager-01-open-project", _manager("proj-open", "Opened the nexus project.")),
    ("manager-02-session-status", _manager(
        "sess-auth", "The auth refactor is running and its last step passed.")),
    ("manager-03-stop-session", _manager("sess-stop", "Stopped the build session.")),
    ("status-01-needs", _status("status-needs-pending")),
    ("status-02-whats-up", _status("status-whats-up-wav")),
    ("tone-01-excited", _tone("tone-1-excited")),
    ("tone-02-sad", _tone("tone-3-sad")),
]


def write_wav(path: Path, x: np.ndarray, rate: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    y = np.clip(np.asarray(x, dtype=np.float32), -1.0, 1.0)
    pcm = (y * 32767.0).astype("<i2")
    with wave.open(str(path), "w") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm.tobytes())


def write_input(path: Path, x: np.ndarray) -> None:
    write_wav(path, x, 16000)


def _synth_text(key: str, text: str) -> np.ndarray:
    x, _, _ = R.synth_audio({"id": key, "text": text, "transcript": text})
    return x


def run_mode(mode: str, port: int, args) -> dict:
    proc, log_path = R.start_server(mode, port, args)
    results: dict[str, dict] = {}
    try:
        for pair_id, sc in SCENARIOS:
            kind = sc["kind"]
            client = R.connect_ready(f"127.0.0.1:{port}", proc=proc)
            try:
                digest, pending = ("", 0)
                if kind == "status":
                    it = sc["item"]
                    digest, pending = R.item_status(it)
                    if not digest:
                        digest = R.DEFAULT_DIGEST
                    client.set_status(digest, pending)
                else:
                    client.set_status("", 0)
                if kind in ("turn", "delegate", "tone"):
                    it = sc["item"]
                    audio, _, _ = R.synth_audio(it)
                    rec = client.run_turn(
                        1, audio,
                        input_text=it.get("transcript") or it.get("text") or "",
                        delegate_reply=it.get("delegate_reply") or "Here is the result from Nexus.",
                        timeout=180)
                    results[pair_id] = {
                        "mode": mode, "input_text": it.get("transcript") or it.get("text") or "",
                        "output_text": rec.done_text, "route": "local",
                        "pcm": bytes(rec.pcm), "rate": rec.rate,
                        "input_pcm": (np.asarray(audio, dtype=np.float32) * 32767).astype("<i2").tobytes(),
                        "cut": None, "barge": None,
                    }
                elif kind == "status":
                    it = sc["item"]
                    audio, _, _ = R.synth_audio(it)
                    rec = client.run_turn(1, audio, input_text=it.get("transcript") or it.get("text") or "",
                                          timeout=180)
                    results[pair_id] = {
                        "mode": mode, "input_text": it.get("transcript") or it.get("text") or "",
                        "output_text": rec.done_text, "route": "status",
                        "pcm": bytes(rec.pcm), "rate": rec.rate,
                        "input_pcm": (np.asarray(audio, dtype=np.float32) * 32767).astype("<i2").tobytes(),
                        "cut": None, "barge": None,
                    }
                else:
                    base_audio, _, _ = R.synth_audio({"id": pair_id + ":base", "text": sc["base_prompt"]})
                    side_audio, _, _ = R.synth_audio({"id": pair_id + ":side", "text": sc["side_text"]})
                    base_rec = client.run_base_interrupted(
                        1, base_audio, at_s=sc["cut_s"], interrupt_audio=side_audio,
                        mode="barge", timeout=180)
                    rec = client.run_turn(2, side_audio, input_text=sc["side_text"], timeout=180)
                    results[pair_id] = {
                        "mode": mode, "input_text": sc["side_text"],
                        "output_text": rec.done_text, "route": "interrupt",
                        "pcm": bytes(rec.pcm), "rate": rec.rate,
                        "input_pcm": (np.asarray(side_audio, dtype=np.float32) * 32767).astype("<i2").tobytes(),
                        "context_pcm": (np.asarray(base_audio, dtype=np.float32) * 32767).astype("<i2").tobytes(),
                        "cut": sc["cut_s"], "barge": bool(base_rec.barge),
                        "base_text": sc["base_prompt"],
                    }
                print(f"[{mode}/{pair_id}] route={results[pair_id]['route']} "
                      f"pcm={len(results[pair_id]['pcm'])}b barge={results[pair_id]['barge']}", flush=True)
            finally:
                client.close()
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except Exception:
            proc.kill()
    return results


def main() -> int:
    OUT.mkdir(parents=True, exist_ok=True)
    CACHE.mkdir(parents=True, exist_ok=True)
    args = SimpleNamespace(delegate_timeout=5.0, barge="trelis")
    all_results = {}
    for mode in ("text", "audio2"):
        port = R.free_port()
        print(f"== listening mode {mode} on port {port} ==", flush=True)
        res = run_mode(mode, port, args)
        all_results[mode] = res
        cdir = CACHE / mode
        cdir.mkdir(parents=True, exist_ok=True)
        for pair_id, entry in res.items():
            (cdir / f"{pair_id}.pcm").write_bytes(entry["pcm"])
            (cdir / f"{pair_id}.json").write_text(json.dumps(
                {k: v for k, v in entry.items() if k not in ("pcm", "input_pcm", "context_pcm")}, indent=2))
    rng = random.Random(20261217)
    key = {}
    score_lines = [
        "# Blind listening pack — Manager voice T vs A2",
        "",
        "Each folder has the user input clip (`input.wav`), and two assistant outputs",
        "`X.wav` and `Y.wav` (same input, same conversation position). For the story",
        "interruption pairs there is also `context.wav` (the story request); the",
        "output answers the side question and then resumes the story.",
        "",
        "Score each output 1–5 (1 = poor, 5 = excellent) for naturalness, voice and",
        "interruption feel. Leave `interruption feel` blank when no interruption occurs.",
        "",
        "| Pair | Category | What the user said | X naturalness | X voice | X interruption | Y naturalness | Y voice | Y interruption | Notes |",
        "|---|---|---|---|---|---|---|---|---|---|",
    ]
    for pair_id, sc in SCENARIOS:
        pdir = OUT / pair_id
        if pdir.exists():
            shutil.rmtree(pdir)
        pdir.mkdir(parents=True)
        t = all_results["text"][pair_id]
        a = all_results["audio2"][pair_id]
        swap = rng.random() < 0.5
        first_mode, second_mode = ("audio2", "text") if swap else ("text", "audio2")
        first, second = all_results[first_mode][pair_id], all_results[second_mode][pair_id]
        key[pair_id] = {"X": first_mode, "Y": second_mode}
        write_input(pdir / "input.wav", np.frombuffer(first["input_pcm"], dtype="<i2").astype(np.float32) / 32768.0)
        if first.get("context_pcm"):
            write_input(pdir / "context.wav",
                        np.frombuffer(first["context_pcm"], dtype="<i2").astype(np.float32) / 32768.0)
        for label, entry in (("X", first), ("Y", second)):
            x = np.frombuffer(entry["pcm"], dtype="<i2").astype(np.float32) / 32768.0
            write_wav(pdir / f"{label}.wav", x, int(entry["rate"]))
        desc = sc.get("base_prompt") or sc.get("item", {}).get("text") or sc.get("item", {}).get("transcript") or ""
        if sc["kind"] == "interrupt":
            said = f"after '{sc['base_prompt']}' cut at {sc['cut_s']} s: '{sc['side_text']}'"
        else:
            said = desc.replace("|", "/")
        score_lines.append(
            f"| {pair_id} | {sc['category']} | {said} |  |  |  |  |  |  |  |")
    score_lines += [
        "",
        "Put your scores in this file or reply with pair + X/Y scores.",
        "The key is in `key.json` (separate file).",
        "",
    ]
    (OUT / "score_sheet.md").write_text("\n".join(score_lines))
    (OUT / "key.json").write_text(json.dumps(key, indent=2) + "\n")
    (OUT / "manifest.json").write_text(json.dumps({
        "created": time.strftime("%Y-%m-%dT%H:%M:%S"),
        "pairs": [p for p, _ in SCENARIOS],
        "key_path": str(OUT / "key.json"),
    }, indent=2))
    print(f"WROTE {OUT} ({len(SCENARIOS)} pairs)")
    print(f"KEY {OUT / 'key.json'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
