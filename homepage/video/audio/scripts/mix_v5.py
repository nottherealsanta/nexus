#!/usr/bin/env python3
"""Mix v5: jon_cheerful_v23 VO with track 4 (EBM) and track 3 (outrun), slots_v5.

Run from homepage/video/audio/ with ../.venv-audio/bin/python scripts/mix_v5.py

- reads vo/jon_cheerful_v23/slots_v5.json (scene slots + explicit music_windows)
- shifts line placement by the scene-start music windows; keeps SCRIPT pauses
- each track keeps its own tempo; its measured drop lands on the scene 9 slot start
- bar-aligned loop extends the track, avoiding silent tails
- ducking: -14 dB under voice and gaps < 2.5 s (hold); gaps >= 2.5 s open to +1.5 dB
  with 0.8 s up / 1.5 s down ramps ending before the next line; last open window holds to the fade
- two-pass loudnorm to -15 LUFS / TP -1.5; music fades in 0.5 s and out over the last 2 s
Outputs v5 mixes, beats_v5 JSONs, 40 s scene 9 A/B MP3 excerpts and report_v5.json.
"""
from __future__ import annotations

import json
import math
import os
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np
import soundfile as sf

HERE = Path(__file__).resolve().parent
AUDIO = HERE.parent
sys.path.insert(0, str(HERE))

_orig_cwd = os.getcwd()
with tempfile.TemporaryDirectory(prefix="mix_v5_import_") as _td:
    os.chdir(_td)
    import mix_variants as mv
os.chdir(_orig_cwd)

import vo_lines as V

SR = 48000
FILM_DROP_SCENE = 9
VO_DIR = AUDIO / "vo" / "jon_cheerful_v23"
SLOTS = VO_DIR / "slots_v5.json"
SCRIPT = AUDIO.parent / "SCRIPT.md"
OUT_DIR = AUDIO / "mix"
WORK = OUT_DIR / "work_v5"

HOLD_GAP = 2.5
DUCK_DB = -14.0
OPEN_DB = 1.5
RAMP_UP = 0.8
RAMP_DOWN = 1.5
RAMP_MARGIN = 0.05

TRACKS = {
    "ebm": {
        "music": AUDIO / "music" / "v3" / "04_dark_electro_ebm.wav",
        "bpm_hint": 125.5,
        "mix": OUT_DIR / "v5_jon_cheerful_ebm.wav",
        "beats": OUT_DIR / "beats_v5_ebm.json",
        "ab": OUT_DIR / "v5_ab_ebm_scene9_40s.mp3",
    },
    "outrun": {
        "music": AUDIO / "music" / "v3" / "03_outrun_aggressive_arps.wav",
        "bpm_hint": 129.6,
        "mix": OUT_DIR / "v5_jon_cheerful_outrun.wav",
        "beats": OUT_DIR / "beats_v5_outrun.json",
        "ab": OUT_DIR / "v5_ab_outrun_scene9_40s.mp3",
    },
}


def sh(args):
    r = subprocess.run(args, capture_output=True, text=True)
    if r.returncode:
        raise RuntimeError(r.stderr[-2000:])
    return r.stderr


def lufs(path):
    o = sh(["ffmpeg", "-nostats", "-i", str(path), "-af", "ebur128=peak=true", "-f", "null", "-"])
    s = o[o.rfind("Summary:"):]
    import re
    return (float(re.search(r"I:\s+(-?[\d.]+) LUFS", s).group(1)),
            float(re.search(r"Peak:\s+(-?[\d.]+) dBFS", s).group(1)))


def probe_duration(path):
    out = subprocess.check_output(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration",
         "-of", "default=noprint_wrappers=1:nokey=1", str(path)], text=True)
    return round(float(out.strip()), 3)


def parse_script(path):
    pauses, texts, order = {}, {}, []
    for line in path.read_text().splitlines():
        m = V.LINE_RE.match(line)
        if not m:
            continue
        lid, pause, text = m.groups()
        pauses[lid] = float(pause)
        texts[lid] = text
        order.append(lid)
    return pauses, texts, order


def load_slots():
    doc = json.loads(SLOTS.read_text())
    slots_int = {}
    for k, v in doc.items():
        if k.isdigit():
            slots_int[int(k)] = (float(v["start"]), float(v["duration"]))
    windows = doc.get("music_windows", [])
    return slots_int, doc, windows


def detect_drop(x, sr):
    """Drop center from the 1 s energy rise (music_info.py), refined to the sharpest 20 ms rise."""
    mono = x.mean(axis=1)
    win = int(0.05 * sr)
    n = len(mono) // win
    frames = mono[:n * win].reshape(n, win)
    e = (frames ** 2).mean(axis=1)
    times = (np.arange(n) + 0.5) * (win / sr)
    k = int(1.0 / (win / sr))
    csum = np.concatenate([[0], np.cumsum(e)])
    idx = np.arange(k, n - k)
    before = (csum[idx] - csum[idx - k]) / k
    after = (csum[idx + k] - csum[idx]) / k
    rise = 20 * np.log10(np.sqrt(after + 1e-12) / np.sqrt(before + 1e-12))
    rise[times[idx] < 8.0] = -np.inf
    bi = int(rise.argmax())
    center = float(times[idx[bi]])
    hop = int(0.005 * sr)
    win2 = int(0.02 * sr)
    sq = np.convolve(mono ** 2, np.ones(win2) / win2, "same")
    idx2 = np.arange(0, len(mono), hop)
    r = np.sqrt(sq[idx2] + 1e-12)
    db = 20 * np.log10(r + 1e-6)
    a = max(6, int((center - 0.8) * sr / hop))
    b = min(len(db), int((center + 0.8) * sr / hop))
    jump = db[a:b] - db[a - 6:b - 6]
    onset = (a + int(jump.argmax())) * hop / sr
    return round(onset, 3), round(center, 3), round(float(rise[bi]), 1)


def build_music(x, sr, bpm, drop_track, start_offset, dur):
    beat = 60.0 / bpm
    loop_len = 16 * beat
    mono = x.mean(axis=1)
    win = int(0.05 * sr)
    n = len(mono) // win
    rms = np.sqrt((mono[:n * win].reshape(n, win) ** 2).mean(axis=1) + 1e-12)
    loud = np.where(20 * np.log10(rms) > -55.0)[0]
    usable_end = (loud[-1] + 1) * win / sr
    D = drop_track
    k = max(1, math.floor((usable_end - D) / loop_len))
    E = D + loop_len * k
    iD, iE = round(D * sr), round(E * sr)
    i0 = round(start_offset * sr)
    n_total = round(dur * SR)
    xf = int(0.03 * sr)
    out = [x[i0:iE].copy()]
    n_have = len(out[0])
    loop_seg = x[iD:iE]
    while n_have < n_total + SR:
        seg = loop_seg.copy()
        tail = x[iE:iE + xf]
        if len(tail) == xf:
            w = np.linspace(0, 1, xf)[:, None]
            seg[:xf] = seg[:xf] * w ** 0.5 + tail * (1 - w) ** 0.5
        out.append(seg)
        n_have += len(seg)
    m = np.concatenate(out)[:n_total].astype(np.float32)
    t = np.arange(n_total) / SR
    fi = np.clip(t / 0.5, 0, 1)
    m *= (0.5 - 0.5 * np.cos(np.pi * fi))[:, None]
    return m, {"usable_end_s": round(float(usable_end), 3), "drop_track_s": round(float(D), 3),
               "start_offset_s": round(float(start_offset), 3),
               "loop_end_track_s": round(float(E), 3),
               "loop_len_s": round(float(E - D), 3),
               "film_time_of_loop": round(float(E - start_offset), 3),
               "looped": bool(E - start_offset < dur)}


def place_vo(slots_int, windows):
    pauses, texts, order = parse_script(SCRIPT)
    scene_start_window = {}
    for w in windows:
        sc = int(w["scene"])
        if sc in slots_int and abs(float(w["start"]) - slots_int[sc][0]) < 1e-6:
            scene_start_window[sc] = scene_start_window.get(sc, 0.0) + float(w["duration"])
    placements = []
    cur_scene = None
    t = 0.0
    for lid in order:
        scene = int(lid[:2])
        if scene != cur_scene:
            cur_scene = scene
            t = slots_int[scene][0] + scene_start_window.get(scene, 0.0)
        t += pauses[lid]
        src_path = VO_DIR / f"{lid}.wav"
        if not src_path.exists():
            raise FileNotFoundError(src_path)
        dur = probe_duration(src_path)
        placements.append({"id": lid, "scene": scene, "start": round(t, 4),
                           "end": round(t + dur, 4), "dur": dur, "src": str(src_path)})
        t += dur
    return placements


def build_vo_stem(placements, n_total):
    stem = np.zeros((n_total, 2), dtype=np.float32)
    plan = []
    for p in placements:
        tmp = WORK / f"vo_{p['id']}.wav"
        sh(["ffmpeg", "-y", "-v", "error", "-i", str(p["src"]), "-ar", str(SR), "-ac", "2",
            "-c:a", "pcm_f32le", str(tmp)])
        li, _ = lufs(tmp)
        gain = 10 ** ((-16.0 - li) / 20)
        y, sr = sf.read(tmp, dtype="float32")
        if y.ndim == 1:
            y = np.stack([y, y], axis=1)
        y = y * gain
        pk = float(np.abs(y).max())
        if pk > 0.9:
            y *= 0.9 / pk
        i0 = round(p["start"] * SR)
        n = min(len(y), n_total - i0)
        stem[i0:i0 + n] += y[:n]
        plan.append({"id": p["id"], "scene": p["scene"], "start": p["start"],
                     "end": p["end"], "dur": p["dur"], "lufs_in": round(li, 2),
                     "gain_db": round(20 * math.log10(gain), 2)})
    return stem, plan


def voice_regions(placements):
    regions = []
    for p in placements:
        if regions and p["start"] - regions[-1][1] < HOLD_GAP:
            regions[-1][1] = max(regions[-1][1], p["end"])
        else:
            regions.append([p["start"], p["end"]])
    return regions


def envelope_gain(placements, n_total, dur):
    t = np.arange(n_total) / SR
    regions = voice_regions(placements)
    # all voice-free stretches, including before the first line and after the last
    raw_gaps = []
    prev = 0.0
    for s, e in regions:
        if s > prev:
            raw_gaps.append((prev, s))
        prev = max(prev, e)
    if dur > prev:
        raw_gaps.append((prev, dur))
    long_gaps = [(a, b) for a, b in raw_gaps if b - a >= HOLD_GAP]
    gain_db = np.full(n_total, DUCK_DB, dtype=np.float64)
    opens = []
    for a, b in long_gaps:
        up_end = min(b, a + RAMP_UP)
        i0, i1 = max(0, int(a * SR)), min(n_total, int(up_end * SR))
        if i1 > i0:
            x = (t[i0:i1] - a) / RAMP_UP
            frac = 0.5 - 0.5 * np.cos(np.pi * np.clip(x, 0, 1))
            gain_db[i0:i1] = np.maximum(gain_db[i0:i1], DUCK_DB + (OPEN_DB - DUCK_DB) * frac)
        is_final = b >= dur - 0.01
        if not is_final:
            down_end = b - RAMP_MARGIN
            down_start = max(up_end, down_end - RAMP_DOWN)
            i1b, i2 = max(0, int(up_end * SR)), min(n_total, int(down_start * SR))
            if i2 > i1b:
                gain_db[i1b:i2] = np.maximum(gain_db[i1b:i2], OPEN_DB)
            i2b, i3 = max(0, int(down_start * SR)), min(n_total, int(down_end * SR))
            if i3 > i2b:
                x = (t[i2b:i3] - down_start) / RAMP_DOWN
                frac = 0.5 + 0.5 * np.cos(np.pi * np.clip(x, 0, 1))
                gain_db[i2b:i3] = np.maximum(gain_db[i2b:i3], DUCK_DB + (OPEN_DB - DUCK_DB) * frac)
        else:
            i1b = max(0, int(up_end * SR))
            if n_total > i1b:
                gain_db[i1b:] = OPEN_DB
            down_start = None
            down_end = None
        opens.append({"start": round(a, 3), "end": round(b, 3),
                      "ramp_up_end": round(up_end, 3),
                      "ramp_down_start": round(down_start, 3) if down_start is not None else None,
                      "ramp_down_end": round(down_end, 3) if down_end is not None else None,
                      "holds_to_end": bool(is_final)})
    all_gaps = [{"start": round(a, 3), "end": round(b, 3), "length": round(b - a, 3)}
                for a, b in raw_gaps]
    return (10 ** (gain_db / 20.0)).astype(np.float32), {
        "duck_db": DUCK_DB, "open_db": OPEN_DB, "hold_gap_s": HOLD_GAP,
        "ramp_up_s": RAMP_UP, "ramp_down_s": RAMP_DOWN,
        "voice_regions": [[round(a, 3), round(b, 3)] for a, b in regions],
        "gaps": all_gaps,
        "open_windows": opens,
        "longest_gap_s": round(max((g["length"] for g in all_gaps), default=0.0), 3),
    }


def build_beats(bpm, beat, drop_film, dur, info, path):
    bar = 4 * beat
    beats, bars = [], []
    kmin = int(math.floor((0 - drop_film) / beat)) - 1
    kmax = int(math.ceil((dur - drop_film) / beat)) + 1
    for k in range(kmin, kmax + 1):
        x = drop_film + k * beat
        if -1e-6 <= x <= dur + 1e-6:
            beats.append(round(x, 4))
    bmin = int(math.floor((0 - drop_film) / bar)) - 1
    bmax = int(math.ceil((dur - drop_film) / bar)) + 1
    for k in range(bmin, bmax + 1):
        x = drop_film + k * bar
        if -1e-6 <= x <= dur + 1e-6:
            bars.append(round(x, 4))
    beats = sorted(set(beats))
    bars = sorted(set(round(x, 4) for x in bars) | {round(drop_film, 4)})
    data = {"bpm": round(float(bpm), 3), "beat_seconds": round(float(beat), 6),
            "bar_seconds": round(float(bar), 6), "time_signature": "4/4",
            "film_duration": round(float(dur), 3),
            "drop_film_time": round(float(drop_film), 4),
            "drop_track_time": info["drop_track_s"],
            "start_offset_track_time": info["start_offset_s"],
            "bpm_source": "mix_variants.measure (comb + low-band phase)",
            "beats": beats, "bars": bars}
    path.write_text(json.dumps(data, indent=1) + "\n")
    return data


def render_track(name, cfg, placements, slots_int, dur, scene9_start):
    x, sr = sf.read(str(cfg["music"]), dtype="float32", always_2d=True)
    if sr != SR:
        raise RuntimeError(f"expected 48 kHz for {name}, got {sr}")
    drop_onset, drop_center, drop_rise = detect_drop(x, sr)
    mv.BIAS = mv.phase_bias()
    hint = cfg["bpm_hint"]
    bpm, ph = mv.measure(str(cfg["music"]), (hint * 0.96, hint * 1.04), 0.001)
    beat = 60.0 / bpm
    start_offset = drop_onset - scene9_start
    if start_offset < 0:
        raise RuntimeError(f"drop of {name} is before scene 9 start")
    n_total = round(dur * SR)
    music, minfo = build_music(x, sr, bpm, drop_onset, start_offset, dur)
    vo, plan = build_vo_stem(placements, n_total)
    duck, env = envelope_gain(placements, n_total, dur)
    t = np.arange(n_total) / SR
    music = music * duck[:, None]
    fade = 0.5 + 0.5 * np.cos(np.pi * np.clip((t - (dur - 2.0)) / 2.0, 0, 1))
    music *= fade[:, None]
    mix = (music + vo).astype(np.float32)
    raw = WORK / f"raw_v5_{name}.wav"
    sf.write(raw, np.clip(mix, -4, 4), SR, subtype="FLOAT")
    o = sh(["ffmpeg", "-nostats", "-i", str(raw),
            "-af", "loudnorm=I=-15:TP=-1.5:LRA=11:print_format=json", "-f", "null", "-"])
    j = json.loads(o[o.rfind("{"):o.rfind("}") + 1])
    out = cfg["mix"]
    sh(["ffmpeg", "-y", "-v", "error", "-i", str(raw), "-af",
        f"loudnorm=I=-15:TP=-1.5:LRA=11:measured_I={j['input_i']}:measured_TP={j['input_tp']}:"
        f"measured_LRA={j['input_lra']}:measured_thresh={j['input_thresh']}:offset={j['target_offset']}:"
        f"linear=true,alimiter=limit=0.82:level=disabled,aresample=48000,"
        f"apad=whole_dur={dur:.3f},atrim=0:{dur:.3f}",
        "-ar", str(SR), "-ac", "2", "-c:a", "pcm_s24le", str(out)])
    y, _ = sf.read(str(out), dtype="float64", always_2d=True)
    if len(y) > n_total:
        y = y[:n_total]
    elif len(y) < n_total:
        y = np.pad(y, ((0, n_total - len(y)), (0, 0)))
    sf.write(str(out), y, SR, subtype="PCM_24")
    li, tp = lufs(out)
    info = sf.info(str(out))
    beats = build_beats(bpm, beat, scene9_start, dur, minfo, cfg["beats"])
    ab_start = max(0.0, scene9_start - 6.0)
    sh(["ffmpeg", "-y", "-v", "error", "-ss", f"{ab_start:.3f}", "-t", "40", "-i", str(out),
        "-c:a", "libmp3lame", "-b:a", "192k", str(cfg["ab"])])
    return {
        "track": name, "file": str(cfg["music"]), "measured_bpm": round(float(bpm), 3),
        "grid_phase_s": round(float(ph), 4), "beat_s": round(beat, 6),
        "bar_s": round(4 * beat, 6), "drop_onset_track_s": drop_onset,
        "drop_center_track_s": drop_center, "drop_rise_db": drop_rise,
        "film_drop_s": scene9_start, **minfo,
        "mix": {"file": str(out), "seconds": info.frames / info.samplerate,
                "samplerate": info.samplerate, "channels": info.channels,
                "frames": info.frames, "lufs": li, "true_peak_dbtp": tp,
                "loudnorm_pass1": j},
        "beats": {"file": str(cfg["beats"]), "n_beats": len(beats["beats"]),
                  "n_bars": len(beats["bars"])},
        "ab_excerpt": {"file": str(cfg["ab"]), "start": round(ab_start, 3), "duration": 40.0},
        "envelope": env,
    }


def main():
    WORK.mkdir(parents=True, exist_ok=True)
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    slots_int, slots_doc, windows = load_slots()
    dur = round(max(s + d for s, d in slots_int.values()), 3)
    scene9_start = slots_int[FILM_DROP_SCENE][0]
    placements = place_vo(slots_int, windows)
    report = {"profile": "jon_cheerful_v23", "slots_file": str(SLOTS),
              "slots": slots_doc, "film_duration": dur,
              "scene9_start": scene9_start, "vo_plan": placements, "tracks": {}}
    for name, cfg in TRACKS.items():
        r = render_track(name, cfg, placements, slots_int, dur, scene9_start)
        report["tracks"][name] = r
        print(json.dumps({"track": name, "bpm": r["measured_bpm"],
                          "drop_track": r["drop_onset_track_s"],
                          "start_offset": r["start_offset_s"],
                          "loop": r["looped"], "film_drop": scene9_start,
                          "lufs": r["mix"]["lufs"], "tp": r["mix"]["true_peak_dbtp"],
                          "seconds": r["mix"]["seconds"], "mix": r["mix"]["file"],
                          "beats": r["beats"]["file"], "ab": r["ab_excerpt"]["file"],
                          "ab_start": r["ab_excerpt"]["start"],
                          "open_windows": r["envelope"]["open_windows"],
                          "longest_gap_s": r["envelope"]["longest_gap_s"]}, indent=1), flush=True)
    (OUT_DIR / "report_v5.json").write_text(json.dumps(report, indent=1) + "\n")


if __name__ == "__main__":
    main()
