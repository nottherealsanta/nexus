#!/usr/bin/env python3
"""Render SCRIPT.md voiceover lines, one WAV per line, with Libra TTS (voice jon).

  ../.venv-tts/bin/python scripts/vo_lines.py --profile jon_mixed_v21 --seeds 0,1,2 --preview
  # optional: --ids 01a,01b,... renders just those lines
  # --speed 1.3 time-stretches the chosen line (ffmpeg atempo); --reuse-from copies
  # existing unchanged lines from another profile dir, speed-stretching them too.

Each line is rendered to vo/<profile>/<id>_s<seed>.wav; the chosen seed (picks map,
default the first seed) is copied to vo/<profile>/<id>.wav. Durations are measured
with ffprobe and written to vo/<profile>/durations.json. Prompts and inline tags
live in the delivery profiles below; SCRIPT.md stays clean. --preview builds the
whole-film preview at vo/<profile>/preview.wav, using vo/<profile>/slots.json scene
slots when present, otherwise the slots in SCRIPT.md. vo/jon/ is not touched.
"""
from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

VIDEO_DIR = Path(__file__).resolve().parents[2]
VOICE_DIR = Path(__file__).resolve().parents[1]
DEFAULT_SCRIPT = VIDEO_DIR / "SCRIPT.md"
DEFAULT_VO = VOICE_DIR / "vo"
VOICE = "jon"

ALL_IDS = [
    "01a", "01b",
    "02a", "02b", "02c", "02d", "02e", "02f",
    "03a", "03b",
    "04a", "04b", "04c", "04d", "04e",
    "05a", "05b",
    "06a", "06b", "06c", "06d", "06e",
    "07a", "07b",
    "08a", "08b",
    "09a", "09b", "09c", "09d", "09e", "09f",
    "10a", "10b", "10c", "10d",
]

LINE_RE = re.compile(r"^-\s+(\d{2}[a-z])\s*\|\s*([0-9]+(?:\.[0-9]+)?)\s*\|\s*(.+?)\s*$")
SCENE_RE = re.compile(r"^###\s+(\d+)\s+·.*?\((\d+):(\d+(?:\.\d+)?)[-–](\d+):(\d+(?:\.\d+)?)\)")
TAG_RE = re.compile(r"<[^<>]{1,40}>")


def _profile(default_style, default_pace, overrides=None):
    """dict line id -> (style, pace, text with optional inline tags or None)."""
    overrides = overrides or {}
    return {lid: overrides.get(lid, (default_style, default_pace, None)) for lid in ALL_IDS}


PROFILES = {
    "jon_cheerful": {
        "lines": _profile("cheerful", "fast"),
        "picks": {
            "01a": 0, "01b": 2, "01c": 1, "01d": 0, "02a": 2, "02b": 2,
            "02c": 0, "02d": 0, "02e": 0, "02f": 0, "02g": 2, "03c": 0,
            "03d": 0, "06d": 0, "06e": 2, "08c": 2, "10c": 1,
            "10d": 0,
        },
    },
    "jon_dry": {
        "lines": _profile("documentary", None, {
            "01d": ("wry", "slow", "It doesn't need you. <chuckle> It's nothing personal."),
            "02d": ("wry", "slow", None),
            "02e": ("calm", None, None),
            "02g": ("wry", "slow", "Yes, from bed. <chuckle> Nobody has to know."),
            "03b": ("calm", None, None),
            "03d": ("wry", "slow", None),
            "04c": ("calm", None, None),
            "04d": ("calm", None, None),
            "04e": ("wry", "slow", "Finally, <short pause> a colleague who reads the whole thread."),
            "05c": ("wry", "slow", None),
            "06b": ("calm", None, None),
            "06d": ("wry", "slow", None),
            "06e": ("wry", "slow", "<chuckle> make it pop."),
            "07b": ("wry", "slow", None),
            "08c": ("wry", "slow", "No restart. <short pause> No retraining."),
            "09d": ("calm", None, None),
            "09g": ("wry", "slow", None),
            "10b": ("calm", None, None),
            "10c": ("wry", "slow", None),
            "10d": ("wry", "slow", None),
        }),
        "picks": {
            "01a": 2, "01b": 1, "01c": 2, "01d": 1, "02a": 0, "02b": 0,
            "02c": 0, "02d": 2, "02e": 1, "02f": 0, "02g": 2, "03c": 1,
            "03d": 0, "06d": 2, "06e": 0, "08c": 1, "10c": 2,
            "10d": 2,
        },
    },
    "jon_dramatic": {
        "lines": _profile("serious", None, {
            "01a": ("dramatic", None, None),
            "01d": ("wry", "slow", "It doesn't need you. <short pause> It's nothing personal."),
            "02a": ("dramatic", None, None),
            "02b": ("serious", None, None),
            "02c": ("serious", None, "Type in one, and it shows up in the other. <short pause> Live."),
            "02d": ("wry", "slow", None),
            "02f": ("calm", None, None),
            "02g": ("wry", "slow", "Yes, from bed. <short pause> Nobody has to know."),
            "03c": ("wry", "slow", None),
            "03d": ("wry", "slow", "<short pause> Publicly."),
            "04a": ("dramatic", None, None),
            "04e": ("wry", "slow", "Finally, <short pause> a colleague who reads the whole thread."),
            "05c": ("wry", "slow", None),
            "06b": ("calm", None, None),
            "06d": ("wry", "slow", "Finally, <short pause> a precise way to say:"),
            "06e": ("wry", "slow", "<sigh> make it pop."),
            "07b": ("wry", "slow", "More tools. <short pause> Fewer tabs."),
            "08c": ("wry", "slow", "No restart. <short pause> No retraining."),
            "09a": ("dramatic", None, None),
            "09d": ("calm", None, None),
            "09g": ("wry", "slow", "<sigh> Even the bad ideas."),
            "10a": ("dramatic", None, "One server, on your laptop. <short pause> Every client. <short pause> Every model."),
            "10b": ("dramatic", None, None),
            "10c": ("dramatic", None, None),
            "10d": ("wry", "slow", "<short pause> Or let it."),
        }),
        "picks": {
            "01a": 0, "01b": 0, "01c": 0, "01d": 2, "02a": 0, "02b": 0,
            "02c": 0, "02d": 2, "02e": 2, "02f": 1, "02g": 0, "03c": 0,
            "03d": 0, "06d": 0, "06e": 0, "08c": 1, "10c": 1,
            "10d": 0,
        },
    },
    "jon_mixed_v21": {
        "lines": _profile("documentary", "fast", {
            "01a": ("warm", "fast", None),
            "01b": ("serious", "fast", None),
            "01c": ("wry", "slow", "<chuckle> Nothing personal."),
            "02a": ("warm", "fast", None),
            "02b": ("warm", "fast", None),
            "02c": ("documentary", "fast", None),
            "02d": ("serious", "fast", None),
            "02e": ("documentary", "fast", None),
            "02f": ("warm", "fast", None),
            "02g": ("wry", "slow", "Yes, from bed. <short pause> Nobody has to know."),
            "03a": ("documentary", "fast", None),
            "03b": ("wry", "slow", None),
            "03c": ("wry", "slow", "<short pause> Publicly."),
            "04a": ("serious", "fast", None),
            "04b": ("documentary", "fast", None),
            "04c": ("warm", "fast", None),
            "04d": ("warm", "fast", None),
            "04e": ("wry", "slow", "Finally, <short pause> a colleague who reads the whole thread."),
            "05a": ("serious", "fast", None),
            "05b": ("documentary", "fast", None),
            "05c": ("wry", "slow", None),
            "06a": ("warm", "fast", None),
            "06b": ("warm", "fast", None),
            "06c": ("documentary", "fast", None),
            "06d": ("wry", "slow", "Finally, <short pause> a precise way to say:"),
            "06e": ("wry", "slow", "<short pause> make it pop."),
            "07a": ("documentary", "fast", None),
            "07b": ("wry", "slow", "More tools. <short pause> Fewer tabs."),
            "08a": ("documentary", "fast", None),
            "08b": ("wry", "slow", "No restart. <short pause> No retraining."),
            "08c": ("wry", "slow", "<chuckle> No team offsite."),
            "09a": ("documentary", "fast", None),
            "09b": ("documentary", "fast", None),
            "09c": ("warm", "fast", None),
            "09d": ("documentary", "fast", None),
            "09e": ("documentary", "fast", None),
            "09f": ("wry", "slow", "<chuckle> Even the bad ideas."),
            "10a": ("warm", "fast", None),
            "10b": ("warm", "fast", None),
            "10c": ("wry", "slow", None),
            "10d": ("wry", "slow", "<short pause> Or let it."),
        }),
        "picks": {
            "01a": 1, "01b": 0, "01c": 0, "02a": 1, "02b": 0, "02c": 1,
            "02d": 2, "02e": 0, "02f": 1, "02g": 0, "03a": 2, "03b": 1,
            "03c": 0, "04a": 1, "04b": 1, "04c": 0, "04d": 0, "04e": 2,
            "05a": 0, "05b": 0, "05c": 0, "06a": 1, "06b": 0, "06c": 1,
            "06d": 0, "06e": 2, "07a": 0, "07b": 0, "08a": 0, "08b": 1,
            "08c": 1, "09a": 2, "09b": 0, "09c": 1, "09d": 0, "09e": 0,
            "09f": 1, "10a": 2, "10b": 2, "10c": 1, "10d": 0,
        },
    },
    "jon_cheerful_v23": {
        "lines": _profile("cheerful", None, {
            "10a": ("cheerful", "fast", None),
            "10b": ("cheerful", "fast", None),
        }),
        "picks": {
            "01a": 0, "01b": 0, "02a": 0, "02b": 2, "02c": 2, "02d": 0,
            "02e": 0, "02f": 0, "03a": 2, "03b": 0, "04a": 1,
            "04b": 0, "04c": 2, "04d": 2, "04e": 2, "05a": 1, "05b": 2,
            "06a": 1, "06b": 0, "06c": 0, "06d": 2, "06e": 0, "07a": 4,
            "07b": 1, "08a": 0, "08b": 1, "09a": 2, "09b": 2, "09c": 1,
            "09d": 1, "09e": 1, "09f": 1, "10a": 0, "10b": 1, "10c": 0,
            "10d": 2,
        },
    },
    "jon_cheerful_v30": {
        "lines": _profile("cheerful", None, {
            "10a": ("cheerful", "fast", None),
            "10b": ("cheerful", "fast", None),
        }),
        "picks": {
            "01a": 0, "03b": 1, "05a": 0, "05b": 0, "08a": 0, "08b": 1,
            "09a": 1, "10a": 0,
        },
    },
}


def parse_script(path: Path):
    pauses, texts, order = {}, {}, []
    for line in path.read_text().splitlines():
        m = LINE_RE.match(line)
        if not m:
            continue
        lid, pause, text = m.groups()
        if lid in pauses:
            raise ValueError(f"duplicate line id {lid} in {path}")
        pauses[lid] = float(pause)
        texts[lid] = text
        order.append(lid)
    if not order:
        raise ValueError(f"no voiceover lines found in {path}")
    return pauses, texts, order


def parse_scenes(path: Path):
    """scene number -> (start seconds, end seconds) from SCRIPT.md scene headings."""
    scenes = {}
    for line in path.read_text().splitlines():
        m = SCENE_RE.match(line)
        if m:
            n, smin, ssec, emin, esec = m.groups()
            scenes[int(n)] = (int(smin) * 60 + float(ssec), int(emin) * 60 + float(esec))
    if not scenes:
        raise ValueError(f"no scene headings found in {path}")
    return scenes


def profile_line(profile: dict, lid: str, texts: dict):
    style, pace, text = profile["lines"][lid]
    if text is None:
        text = texts[lid]
    elif " ".join(TAG_RE.sub(" ", text).split()) != " ".join(texts[lid].split()):
        raise ValueError(f"{lid}: profile text differs from SCRIPT.md outside tags: {text!r}")
    return style, pace, text


def probe_duration(path: Path) -> float:
    out = subprocess.check_output(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration",
         "-of", "default=noprint_wrappers=1:nokey=1", str(path)], text=True)
    return round(float(out.strip()), 3)


def update_durations(out_dir: Path, order):
    durations = {}
    for lid in order:
        p = out_dir / f"{lid}.wav"
        if p.exists():
            durations[lid] = probe_duration(p)
    (out_dir / "durations.json").write_text(json.dumps(durations, indent=1) + "\n")
    return durations


def stretch(src: Path, dst: Path, speed: float):
    if abs(speed - 1.0) < 1e-9:
        shutil.copyfile(src, dst)
        return
    subprocess.run(["ffmpeg", "-y", "-v", "error", "-i", str(src),
                    "-af", f"atempo={speed:.8f}", "-ar", "24000", "-ac", "1",
                    "-c:a", "pcm_s16le", str(dst)], check=True)


def build_preview(out_dir: Path, pauses: dict, order, scenes: dict) -> Path:
    """Whole-film VO preview with every scene starting at its slot start."""
    slots_path = out_dir / "slots.json"
    if slots_path.exists():
        slots = json.loads(slots_path.read_text())
        scenes = {int(k): (float(v["start"]), float(v["start"]) + float(v["duration"]))
                  for k, v in slots.items()}
    placements = []
    current_scene = None
    t = 0.0
    max_end = max(end for _, end in scenes.values())
    for lid in order:
        path = out_dir / f"{lid}.wav"
        if not path.exists():
            raise FileNotFoundError(f"preview needs {path}")
        scene = int(lid[:2])
        if scene != current_scene:
            if scene not in scenes:
                raise ValueError(f"no scene slot for {lid}")
            current_scene = scene
            t = float(scenes[scene][0])
        t += pauses[lid]
        dur = probe_duration(path)
        placements.append((path, t))
        max_end = max(max_end, t + dur)
        t += dur
    cmd = ["ffmpeg", "-y", "-loglevel", "error"]
    parts, labels = [], []
    for i, (path, start) in enumerate(placements):
        cmd += ["-i", str(path)]
        parts.append(f"[{i}:a]adelay={int(round(start * 1000))}:all=1[a{i}]")
        labels.append(f"[a{i}]")
    filt = (";".join(parts) + f";{''.join(labels)}"
            f"amix=inputs={len(placements)}:duration=longest:normalize=0,"
            f"apad=whole_dur={max_end:.3f}[out]")
    target = out_dir / "preview.wav"
    cmd += ["-filter_complex", filt, "-map", "[out]", "-ar", "24000", "-ac", "1",
            "-c:a", "pcm_s16le", "-t", f"{max_end:.3f}", str(target)]
    subprocess.run(cmd, check=True)
    return target


def parse_ids(raw, known):
    if raw is None:
        return list(known)
    ids = []
    for x in raw.split(","):
        x = x.strip()
        if not x:
            continue
        if x not in known:
            raise SystemExit(f"unknown id {x!r}; script has {', '.join(known)}")
        if x not in ids:
            ids.append(x)
    if not ids:
        raise SystemExit("no ids selected")
    return ids


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--engine", default="libra", choices=["libra"])
    ap.add_argument("--profile", required=True, choices=sorted(PROFILES))
    ap.add_argument("--ids", default=None, help="comma-separated line ids (default: all lines in SCRIPT.md)")
    ap.add_argument("--seeds", default="0", help="comma-separated integer seeds, e.g. 0,1,2")
    ap.add_argument("--speed", type=float, default=1.0,
                    help="time-stretch factor for the chosen line (ffmpeg atempo, pitch preserved)")
    ap.add_argument("--reuse-from", default=None,
                    help="profile dir to copy unchanged lines from (stretched by --speed)")
    ap.add_argument("--override-pace", default=None, choices=["default", "slow", "fast"],
                    help="override the profile pace for this render (A/B tests)")
    ap.add_argument("--script", default=str(DEFAULT_SCRIPT))
    ap.add_argument("--vo-dir", default=str(DEFAULT_VO))
    ap.add_argument("--preview", action="store_true", help="also build vo/<profile>/preview.wav")
    args = ap.parse_args()

    script_path = Path(args.script)
    pauses, texts, order = parse_script(script_path)
    scenes = parse_scenes(script_path)
    profile = PROFILES[args.profile]
    ids = parse_ids(args.ids, order)
    seeds = [int(s.strip()) for s in args.seeds.split(",") if s.strip()]
    if not seeds:
        raise SystemExit("no seeds selected")
    out_dir = Path(args.vo_dir) / args.profile
    out_dir.mkdir(parents=True, exist_ok=True)

    from libra_tts import LibraTTS
    tts = LibraTTS()
    picks = profile.get("picks", {})
    for lid in ids:
        style, pace, text = profile_line(profile, lid, texts)
        if args.override_pace is not None:
            pace = None if args.override_pace == "default" else args.override_pace
        for seed in seeds:
            audio = tts.synthesize(text, voice=VOICE, style=style, pace=pace, seed=seed)
            tts.save(str(out_dir / f"{lid}_s{seed}.wav"), audio)
        pick = picks.get(lid, seeds[0])
        if pick not in seeds:
            pick = seeds[0]
        stretch(out_dir / f"{lid}_s{pick}.wav", out_dir / f"{lid}.wav", args.speed)
        print(f"{args.profile} {lid} s{pick} {text}", flush=True)

    if args.reuse_from:
        reuse_dir = Path(args.reuse_from)
        for lid in order:
            if lid in ids:
                continue
            src = reuse_dir / f"{lid}.wav"
            if not src.exists():
                raise FileNotFoundError(f"reuse source missing: {src}")
            stretch(src, out_dir / f"{lid}.wav", args.speed)
            print(f"{args.profile} {lid} reused from {reuse_dir.name}", flush=True)

    update_durations(out_dir, order)
    if args.preview:
        target = build_preview(out_dir, pauses, order, scenes)
        print(f"preview: {target} ({probe_duration(target):.2f}s)", flush=True)


if __name__ == "__main__":
    main()
