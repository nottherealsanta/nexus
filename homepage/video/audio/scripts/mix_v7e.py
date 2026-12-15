#!/usr/bin/env python3
"""Mix v7e: jon_cheerful_v30 VO (1.3x) with the v7 outrun track, slots_v7e.

Run from homepage/video/audio/ with ../.venv-audio/bin/python scripts/mix_v7e.py

Same placement/loudness as v7d, cut 4.0 s earlier (no splash) and scenes 3-10
shifted +3 beats for scene 2: the music source is trimmed by 4.0 s at the head
with a 0.25 s linear fade-in; the drop still lands on scene 9 start, so the
music starts 3 beats earlier in the source and the real ending shifts with the
film. Drop on scene 9 start, -15 LUFS / TP -1.5 (post-trim -15.03).
"""
from __future__ import annotations

import json
import math
import os

import numpy as np
import soundfile as sf

import mix_v7 as M

OUT_DIR = M.OUT_DIR

M.SLOTS = M.VO_DIR / "slots_v7e.json"
M.WORK = OUT_DIR / "work_v7e"
M.TRACKS = {
    "outrun": {
        "music": M.AUDIO / "music" / "v7" / "01_outrun_seed73.wav",
        "bpm_hint": 129.6,
        "trim_head_s": 4.0,
        "mix": OUT_DIR / "v7e_jon_cheerful_outrun.wav",
        "beats": OUT_DIR / "beats_v7e_outrun.json",
        "ab": OUT_DIR / "v7e_ab_outrun_scene9_40s.mp3",
    },
}


def trim_to_target(path, target_lufs=-15.03, max_tp=-1.5):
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


def build_music_v7e(x, sr, bpm, drop_track, start_offset, dur):
    beat = 60.0 / bpm
    bar = 4.0 * beat
    track_len = len(x) / sr
    raw_end_film = track_len - start_offset
    extra = dur - raw_end_film
    n_bars = max(0, int(math.floor(extra / bar)))
    loop_len = n_bars * bar
    residual = extra - loop_len
    # Loop a whole number of bars after the drop (3 beats in, 6 bars: 76.96..88.50)
    # so the splice lands just before the track's natural fade (starts ~88.7 s) and
    # the real ending (88.50..89.92) plays through untouched.
    S = drop_track + 3.0 * beat
    E = S + loop_len
    if E > track_len:
        S = max(drop_track, track_len - loop_len - 0.05)
        E = S + loop_len
    i0, iS, iE = round(start_offset * sr), round(S * sr), round(E * sr)
    xf = int(0.03 * sr)
    pre = x[i0:iS].copy()
    loop_seg = x[iS:iE].copy()
    cont = x[iS:].copy()
    after_e = x[iE:iE + xf]
    if len(after_e) == xf and len(cont) >= xf:
        w = np.linspace(0, 1, xf)[:, None]
        cont[:xf] = cont[:xf] * w ** 0.5 + after_e * (1 - w) ** 0.5
    seq = np.concatenate([pre, loop_seg, cont]).astype(np.float32)
    n_total = round(dur * M.SR)
    out = np.zeros((n_total, 2), dtype=np.float32)
    n = min(len(seq), n_total)
    out[:n] = seq[:n]
    # 0.25 s linear fade-in only; the track's own ending fades to silence, then residual silence.
    t = np.arange(n_total) / M.SR
    fi = np.clip(t / 0.25, 0, 1)
    out *= fi[:, None].astype(np.float32)
    film_splice = (S - start_offset) + loop_len
    track_end_film = (track_len - start_offset) + loop_len
    return out, {
        "usable_end_s": round(float(track_len), 3),
        "drop_track_s": round(float(drop_track), 3),
        "start_offset_s": round(float(start_offset), 3),
        "loop_start_track_s": round(float(S), 3),
        "loop_end_track_s": round(float(E), 3),
        "loop_bars": n_bars,
        "loop_len_s": round(float(loop_len), 3),
        "film_time_of_loop": round(float(film_splice), 3),
        "looped": True,
        "real_ending_used": True,
        "real_ending_begins_track_s": round(float(E), 3),
        "real_ending_begins_film_s": round(float(E - start_offset + loop_len), 3),
        "track_end_track_s": round(float(track_len), 3),
        "track_end_film_s": round(float(track_end_film), 3),
        "residual_silence_s": round(float(max(0.0, residual)), 3),
    }


def render_track(name, cfg, placements, slots_int, dur, scene9_start, windows):
    x, sr = sf.read(str(cfg["music"]), dtype="float32", always_2d=True)
    if sr != M.SR:
        raise RuntimeError(f"expected 48 kHz for {name}, got {sr}")
    trim_head = float(cfg.get("trim_head_s", 0.0))
    if trim_head:
        x = x[round(trim_head * sr):]
    drop_onset, drop_center, drop_rise = M.detect_drop(x, sr)
    M.mv.BIAS = M.mv.phase_bias()
    hint = cfg["bpm_hint"]
    bpm, ph = M.mv.measure(str(cfg["music"]), (hint * 0.96, hint * 1.04), 0.001)
    beat = 60.0 / bpm
    start_offset = drop_onset - scene9_start
    if start_offset < 0:
        raise RuntimeError(f"drop of {name} is before scene 9 start")
    n_total = round(dur * M.SR)
    music, minfo = build_music_v7e(x, sr, bpm, drop_onset, start_offset, dur)
    vo, plan = M.build_vo_stem(placements, n_total)
    music = music * np.float32(10 ** (M.MUSIC_DB / 20.0))
    mix = (music + vo).astype(np.float32)
    raw = M.WORK / f"raw_v7e_{name}.wav"
    sf.write(raw, np.clip(mix, -4, 4), M.SR, subtype="FLOAT")
    o = M.sh(["ffmpeg", "-nostats", "-i", str(raw),
              "-af", "loudnorm=I=-15:TP=-1.5:LRA=11:print_format=json", "-f", "null", "-"])
    j = json.loads(o[o.rfind("{"):o.rfind("}") + 1])
    out = cfg["mix"]
    M.sh(["ffmpeg", "-y", "-v", "error", "-i", str(raw), "-af",
          f"loudnorm=I=-15:TP=-1.5:LRA=11:measured_I={j['input_i']}:measured_TP={j['input_tp']}:"
          f"measured_LRA={j['input_lra']}:measured_thresh={j['input_thresh']}:offset={j['target_offset']}:"
          f"linear=true,alimiter=limit=0.82:level=disabled,aresample=48000,"
          f"apad=whole_dur={dur:.3f},atrim=0:{dur:.3f}",
          "-ar", str(M.SR), "-ac", "2", "-c:a", "pcm_s24le", str(out)])
    y, _ = sf.read(str(out), dtype="float64", always_2d=True)
    if len(y) > n_total:
        y = y[:n_total]
    elif len(y) < n_total:
        y = np.pad(y, ((0, n_total - len(y)), (0, 0)))
    sf.write(str(out), y, M.SR, subtype="PCM_24")
    trim_db = trim_to_target(out, target_lufs=-15.03)
    li, tp = M.lufs(out)
    info = sf.info(str(out))
    beats_info = dict(minfo)
    beats_info["drop_track_s"] = round(float(drop_onset + trim_head), 3)
    beats = M.build_beats(bpm, beat, scene9_start, dur, beats_info, cfg["beats"])
    ab_start = max(0.0, scene9_start - 6.0)
    M.sh(["ffmpeg", "-y", "-v", "error", "-ss", f"{ab_start:.3f}", "-t", "40", "-i", str(out),
          "-c:a", "libmp3lame", "-b:a", "192k", str(cfg["ab"])])
    env = {"music_db": M.MUSIC_DB, "fade_in_s": 0.25, "fade_in_curve": "linear",
           "fade_out_s": 0.0, "rises": [],
           "note": "constant level under whole film; music source trimmed 4.0 s at head; "
                   "track real ending fade to silence",
           "music_windows": windows}
    return {
        "track": name, "file": str(cfg["music"]), "measured_bpm": round(float(bpm), 3),
        "grid_phase_s": round(float(ph), 4), "beat_s": round(beat, 6),
        "bar_s": round(4 * beat, 6), "trim_head_s": trim_head,
        "drop_onset_track_s": drop_onset,
        "drop_center_track_s": drop_center, "drop_rise_db": drop_rise,
        "film_drop_s": scene9_start, **minfo,
        "mix": {"file": str(out), "seconds": info.frames / info.samplerate,
                "samplerate": info.samplerate, "channels": info.channels,
                "frames": info.frames, "lufs": li, "true_peak_dbtp": tp,
                "post_trim_db": trim_db, "loudnorm_pass1": j},
        "beats": {"file": str(cfg["beats"]), "n_beats": len(beats["beats"]),
                  "n_bars": len(beats["bars"])},
        "ab_excerpt": {"file": str(cfg["ab"]), "start": round(ab_start, 3), "duration": 40.0},
        "envelope": env,
    }


def main():
    M.WORK.mkdir(parents=True, exist_ok=True)
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    slots_int, slots_doc, windows = M.load_slots()
    dur = round(max(s + d for s, d in slots_int.values()), 3)
    scene9_start = slots_int[M.FILM_DROP_SCENE][0]
    placements = M.place_vo(slots_int, windows)
    for p in placements:
        if p["id"] in ("02c", "02d", "02e", "02f", "04b"):
            print(f"placement {p['id']} start={p['start']:.3f} end={p['end']:.3f} "
                  f"dur={p['dur']:.3f}", flush=True)
    asr_path = M.VO_DIR / "asr_v7e.json"
    asr = json.loads(asr_path.read_text()) if asr_path.exists() else None
    report = {"version": "v7e", "profile": "jon_cheerful_v30",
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
                  "reason": "seed 73 recreation of track 3, trimmed 4.0 s at head for the v7e no-splash cut; "
                            "6-bar loop fills the running time before the natural ending.",
              },
              "tracks": {}}
    for name, cfg in M.TRACKS.items():
        r = render_track(name, cfg, placements, slots_int, dur, scene9_start, windows)
        report["tracks"][name] = r
        print(json.dumps({"track": name, "bpm": r["measured_bpm"],
                          "drop_track": r["drop_onset_track_s"],
                          "start_offset": r["start_offset_s"],
                          "film_drop": scene9_start,
                          "loop_bars": r["loop_bars"],
                          "film_loop": r["film_time_of_loop"],
                          "real_ending_begins_film": r["real_ending_begins_film_s"],
                          "track_end_film": r["track_end_film_s"],
                          "residual_silence": r["residual_silence_s"],
                          "lufs": r["mix"]["lufs"], "tp": r["mix"]["true_peak_dbtp"],
                          "seconds": r["mix"]["seconds"], "mix": r["mix"]["file"],
                          "beats": r["beats"]["file"], "ab": r["ab_excerpt"]["file"],
                          "music_db": r["envelope"]["music_db"]}, indent=1), flush=True)
    (OUT_DIR / "report_v7e.json").write_text(json.dumps(report, indent=1) + "\n")


if __name__ == "__main__":
    main()
