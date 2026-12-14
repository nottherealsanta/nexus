#!/usr/bin/env python3
"""Mix v7c: jon_cheerful_v30 VO (1.3x) with the v7 90 s outrun track, slots_v7c.

Run from homepage/video/audio/ with ../.venv-audio/bin/python scripts/mix_v7c.py

Reuses the v7 processing in mix_v7.py; changes only the re-timed slots (04b "Builders
work in parallel"), the work dir, output names and report. Flat -14 dB music bed,
drop on the scene 9 start, -15 LUFS / TP -1.5.
"""
from __future__ import annotations

import json
import os
import subprocess

import numpy as np

import mix_v7 as M

OUT_DIR = M.OUT_DIR

M.SLOTS = M.VO_DIR / "slots_v7c.json"
M.WORK = OUT_DIR / "work_v7c"
M.TRACKS = {
    "outrun": {
        "music": M.AUDIO / "music" / "v7" / "01_outrun_seed73.wav",
        "bpm_hint": 129.6,
        "mix": OUT_DIR / "v7c_jon_cheerful_outrun.wav",
        "beats": OUT_DIR / "beats_v7c_outrun.json",
        "ab": OUT_DIR / "v7c_ab_outrun_scene9_40s.mp3",
    },
}


def trim_to_target(path, target_lufs=-15.0, max_tp=-1.5):
    """Small static gain trim after loudnorm so the measured integrated loudness hits the target."""
    o = M.sh(["ffmpeg", "-nostats", "-i", str(path),
              "-af", "loudnorm=I=-15:TP=-1.5:LRA=11:print_format=json", "-f", "null", "-"])
    j = json.loads(o[o.rfind("{"):o.rfind("}") + 1])
    gain = min(target_lufs - float(j["input_i"]), max_tp - float(j["input_tp"]))
    if abs(gain) < 0.03:
        return 0.0
    tmp = path.with_name(path.stem + ".trim.wav")
    M.sh(["ffmpeg", "-y", "-v", "error", "-i", str(path), "-af", f"volume={gain:.3f}dB",
          "-ar", str(M.SR), "-ac", "2", "-c:a", "pcm_s24le", str(tmp)])
    os.replace(tmp, path)
    return round(gain, 3)


def main():
    M.WORK.mkdir(parents=True, exist_ok=True)
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    slots_int, slots_doc, windows = M.load_slots()
    dur = round(max(s + d for s, d in slots_int.values()), 3)
    scene9_start = slots_int[M.FILM_DROP_SCENE][0]
    placements = M.place_vo(slots_int, windows)
    asr_path = M.VO_DIR / "asr_v7c.json"
    asr = json.loads(asr_path.read_text()) if asr_path.exists() else None
    report = {"version": "v7c", "profile": "jon_cheerful_v30",
              "slots_file": str(M.SLOTS), "slots": slots_doc,
              "film_duration": dur, "scene9_start": scene9_start,
              "vo_plan": placements,
              "asr": None if asr is None else {
                  "file": str(asr_path), "model": asr.get("model"),
                  "mean_wer": round(float(np.mean([l["wer"] for l in asr["lines"]])), 4),
                  "max_wer": max(l["wer"] for l in asr["lines"]),
                  "nonzero": [{"id": l["id"], "wer": l["wer"], "asr": l["asr"]}
                              for l in asr["lines"] if l["wer"] > 0]},
              "music_selection": {
                  "chosen": str(M.TRACKS["outrun"]["music"]),
                  "seed": 73,
                  "candidates": str(M.AUDIO / "music" / "v7" / "info.json"),
                  "reason": "seed 73 recreation of track 3: 130.0 BPM (ref 129.64), RMS -18.0 dBFS (ref -18.49), "
                            "clean fade-out ending (last 0.5 s -67.6 dBFS), no clipping (peak -1.99 dBFS), and its "
                            "drop at 76.73 s maps onto the scene 9 cut without cutting into the intro.",
              },
              "tracks": {}}
    for name, cfg in M.TRACKS.items():
        r = M.render_track(name, cfg, placements, slots_int, dur, scene9_start, windows)
        trim_db = trim_to_target(cfg["mix"], target_lufs=-15.03)
        if trim_db:
            li, tp = M.lufs(cfg["mix"])
            r["mix"]["lufs"], r["mix"]["true_peak_dbtp"] = li, tp
            r["mix"]["post_trim_db"] = trim_db
        report["tracks"][name] = r
        print(json.dumps({"track": name, "bpm": r["measured_bpm"],
                          "drop_track": r["drop_onset_track_s"],
                          "start_offset": r["start_offset_s"],
                          "loop": r["looped"], "film_drop": scene9_start,
                          "lufs": r["mix"]["lufs"], "tp": r["mix"]["true_peak_dbtp"],
                          "seconds": r["mix"]["seconds"], "mix": r["mix"]["file"],
                          "beats": r["beats"]["file"], "ab": r["ab_excerpt"]["file"],
                          "ab_start": r["ab_excerpt"]["start"],
                          "music_db": r["envelope"]["music_db"]}, indent=1), flush=True)
    (OUT_DIR / "report_v7c.json").write_text(json.dumps(report, indent=1) + "\n")


if __name__ == "__main__":
    main()
