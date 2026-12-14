#!/usr/bin/env python3
"""Mix v3: track 4 (04_dark_electro_ebm) + picked jon_mixed_v21 VO.

Run from homepage/video/audio/ with ../.venv-audio/bin/python scripts/mix_v3.py

- keeps the track's tempo (no time-stretch); measures BPM/phase with mix_variants' beat/bar logic
- aligns the track's drop to film 116.7 s (scene 9) on a bar boundary; starts track ~8.6 s in
  with a 0.5 s fade-in, and extends the last drop section by bar-aligned looping to cover 150 s
- places every picked line of vo/jon_mixed_v21 at slots.json scene start + SCRIPT.md pauses
- ducks music -20 dB under voice (-10 dB in scene 1), smooth attack/release
- two-pass loudnorm to -15 LUFS / TP -1.5; fades out over the last 2 s to 150.0 s
Outputs audio/mix/v3_jon_mixed_ebm.wav (48 kHz stereo) and audio/mix/beats.json.
"""
from __future__ import annotations

import json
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

# mix_variants creates mixes/work on import, so import it from a scratch cwd.
_orig_cwd = os.getcwd()
with tempfile.TemporaryDirectory(prefix="mix_v3_import_") as _td:
    os.chdir(_td)
    import mix_variants as mv
os.chdir(_orig_cwd)

SR = 48000
DUR = 150.0
NS = round(DUR * SR)
FILM_DROP = 116.7
MUSIC = AUDIO / "music" / "v3" / "04_dark_electro_ebm.wav"
VO_DIR = AUDIO / "vo" / "jon_mixed_v21"
SLOTS = VO_DIR / "slots.json"
SCRIPT = AUDIO.parent / "SCRIPT.md"
OUT_DIR = AUDIO / "mix"
OUT = OUT_DIR / "v3_jon_mixed_ebm.wav"
BEATS = OUT_DIR / "beats.json"
WORK = OUT_DIR / "work"

sys.path.insert(0, str(HERE))
import vo_lines as V

LINE_RE = V.LINE_RE
TAG_RE = V.TAG_RE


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


def detect_drop(x, sr):
    """Find the main drop: 1 s energy rise (music_info.py) refined to the 10 ms onset."""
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
    n2 = len(mono) // hop
    r = np.sqrt((mono[:n2 * hop].reshape(n2, hop) ** 2).mean(axis=1))
    db = 20 * np.log10(r + 1e-6)
    a = max(0, int((center - 0.5) * sr / hop))
    b = min(n2, int((center + 0.5) * sr / hop))
    # first 5 ms frame above -35 dB after the silent break before the drop
    above = np.where(db[a:b] > -35.0)[0]
    onset = (a + int(above[0])) * hop / sr if len(above) else center
    return round(onset, 3), round(center, 3), round(float(rise[bi]), 1)


def build_beats(bpm, beat, drop_track, start_offset, out_path: Path):
    bar = 4 * beat
    beats, bars = [], []
    kmin = int(np.floor((0.0 - FILM_DROP) / beat)) - 1
    kmax = int(np.ceil((DUR - FILM_DROP) / beat)) + 1
    for k in range(kmin, kmax + 1):
        t = FILM_DROP + k * beat
        if -1e-6 <= t <= DUR + 1e-6:
            beats.append(round(t, 4))
    bmin = int(np.floor((0.0 - FILM_DROP) / bar)) - 1
    bmax = int(np.ceil((DUR - FILM_DROP) / bar)) + 1
    for k in range(bmin, bmax + 1):
        t = FILM_DROP + k * bar
        if -1e-6 <= t <= DUR + 1e-6:
            bars.append(round(t, 4))
    beats = sorted(set(beats))
    bars = sorted(set(bars))
    if FILM_DROP not in bars:
        bars.append(round(FILM_DROP, 4))
        bars.sort()
    data = {
        "bpm": round(float(bpm), 3),
        "beat_seconds": round(float(beat), 6),
        "bar_seconds": round(float(bar), 6),
        "time_signature": "4/4",
        "film_duration": DUR,
        "drop_film_time": FILM_DROP,
        "drop_track_time": round(float(drop_track), 3),
        "start_offset_track_time": round(float(start_offset), 3),
        "bpm_source": "mix_variants.measure (comb + low-band phase)",
        "beats": beats,
        "bars": bars,
    }
    out_path.write_text(json.dumps(data, indent=1) + "\n")
    return data


def load_slots_scene_starts():
    slots = json.loads(SLOTS.read_text())
    return {int(k): float(v["start"]) for k, v in slots.items()}, slots


def parse_script(path):
    pauses, texts, order = {}, {}, []
    for line in path.read_text().splitlines():
        m = LINE_RE.match(line)
        if not m:
            continue
        lid, pause, text = m.groups()
        pauses[lid] = float(pause)
        texts[lid] = text
        order.append(lid)
    return pauses, texts, order


def place_vo():
    pauses, texts, order = parse_script(SCRIPT)
    scene_starts, slots = load_slots_scene_starts()
    placements = []
    current_scene = None
    t = 0.0
    for lid in order:
        scene = int(lid[:2])
        if scene != current_scene:
            current_scene = scene
            t = scene_starts[scene]
        t += pauses[lid]
        src = VO_DIR / f"{lid}.wav"
        if not src.exists():
            raise FileNotFoundError(src)
        dur = probe_duration(src)
        placements.append({"id": lid, "scene": scene, "start": round(t, 4),
                           "end": round(t + dur, 4), "dur": dur, "src": src,
                           "text": texts[lid]})
        t += dur
    return placements, slots


def build_music(bpm, drop_track, start_offset, x, sr):
    beat = 60.0 / bpm
    bar = 4 * beat
    # usable end: last 50 ms frame above -55 dBFS
    mono = x.mean(axis=1)
    win = int(0.05 * sr)
    n = len(mono) // win
    rms = np.sqrt((mono[:n * win].reshape(n, win) ** 2).mean(axis=1) + 1e-12)
    loud = np.where(20 * np.log10(rms) > -55.0)[0]
    usable_end = (loud[-1] + 1) * win / sr
    loop_len = 16 * beat  # 4 bars
    E = drop_track + loop_len * np.floor((usable_end - drop_track) / loop_len)
    S = start_offset
    D = drop_track
    i0 = round(S * sr)
    iE = round(E * sr)
    iD = round(D * sr)
    xf = int(0.03 * sr)
    out = [x[i0:iE].copy()]
    n_have = len(out[0])
    loop_seg = x[iD:iE]
    while n_have < NS + sr:
        seg = loop_seg.copy()
        tail = x[iE:iE + xf]
        if len(tail) == xf:
            w = np.linspace(0, 1, xf)[:, None]
            seg[:xf] = seg[:xf] * w ** 0.5 + tail * (1 - w) ** 0.5
        out.append(seg)
        n_have += len(seg)
    m = np.concatenate(out)[:NS].astype(np.float32)
    # short fade-in under cold open
    fade_in = 0.5
    t = np.arange(NS) / SR
    fi = np.clip(t / fade_in, 0, 1)
    m *= (0.5 - 0.5 * np.cos(np.pi * fi))[:, None]
    return m, {"usable_end": round(float(usable_end), 3), "loop_end": round(float(E), 3),
               "loop_len": round(float(E - D), 3), "start_offset": round(float(S), 3)}


def build_vo_stem(placements):
    stem = np.zeros((NS, 2), dtype=np.float32)
    plan = []
    for p in placements:
        tmp = WORK / f"vo_{p['id']}.wav"
        sh(["ffmpeg", "-y", "-v", "error", "-i", str(p["src"]), "-ar", str(SR), "-ac", "2",
            "-c:a", "pcm_f32le", str(tmp)])
        li, _ = lufs(tmp)
        gain = 10 ** ((-16.0 - li) / 20)
        y, sr = sf.read(tmp, dtype="float32")
        if sr != SR:
            raise RuntimeError(f"resample failed for {p['id']}")
        if y.ndim == 1:
            y = np.stack([y, y], axis=1)
        y = y * gain
        pk = float(np.abs(y).max())
        if pk > 0.9:
            y *= 0.9 / pk
        i0 = round(p["start"] * SR)
        n = min(len(y), NS - i0)
        stem[i0:i0 + n] += y[:n]
        plan.append({**{k: p[k] for k in ("id", "scene", "start", "end", "dur")},
                     "lufs_in": round(li, 2), "gain_db": round(20 * np.log10(gain), 2)})
    return stem, plan


def duck_curve(placements, attack=0.15, release=0.30):
    t = np.arange(NS) / SR
    depth = np.zeros(NS, dtype=np.float64)
    for p in placements:
        d = 10.0 if p["scene"] == 1 else 20.0
        env = np.zeros(NS, dtype=np.float64)
        a0, a1 = p["start"] - attack, p["start"]
        b0, b1 = p["end"], p["end"] + release
        i0, i1 = max(0, int(a0 * SR)), min(NS, int(a1 * SR))
        if i1 > i0:
            env[i0:i1] = 0.5 - 0.5 * np.cos(np.pi * (t[i0:i1] - a0) / attack)
        i2, i3 = max(0, int(a1 * SR)), min(NS, int(b0 * SR))
        if i3 > i2:
            env[i2:i3] = 1.0
        i4, i5 = max(0, int(b0 * SR)), min(NS, int(b1 * SR))
        if i5 > i4:
            env[i4:i5] = 0.5 + 0.5 * np.cos(np.pi * (t[i4:i5] - b0) / release)
        depth = np.maximum(depth, env * d)
    return (10 ** (-depth / 20.0)).astype(np.float32)


def render(music, vo, temp_name):
    t = np.arange(NS) / SR
    music = music * duck_curve(PLACEMENTS)[:, None]
    fade = 0.5 + 0.5 * np.cos(np.pi * np.clip((t - (DUR - 2.0)) / 2.0, 0, 1))
    music *= fade[:, None]
    mix = (music + vo).astype(np.float32)
    raw = WORK / f"raw_{temp_name}.wav"
    sf.write(raw, np.clip(mix, -4, 4), SR, subtype="FLOAT")
    o = sh(["ffmpeg", "-nostats", "-i", str(raw),
            "-af", "loudnorm=I=-15:TP=-1.5:LRA=11:print_format=json", "-f", "null", "-"])
    j = json.loads(o[o.rfind("{"):o.rfind("}") + 1])
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    sh(["ffmpeg", "-y", "-v", "error", "-i", str(raw), "-af",
        f"loudnorm=I=-15:TP=-1.5:LRA=11:measured_I={j['input_i']}:measured_TP={j['input_tp']}:"
        f"measured_LRA={j['input_lra']}:measured_thresh={j['input_thresh']}:offset={j['target_offset']}:"
        f"linear=true,alimiter=limit=0.82:level=disabled,aresample=48000,apad=whole_dur={DUR},atrim=0:{DUR}",
        "-ar", str(SR), "-ac", "2", "-c:a", "pcm_s24le", str(OUT)])
    y, _ = sf.read(str(OUT), dtype="float64", always_2d=True)
    if len(y) > NS:
        y = y[:NS]
    elif len(y) < NS:
        y = np.pad(y, ((0, NS - len(y)), (0, 0)))
    sf.write(str(OUT), y, SR, subtype="PCM_24")
    return j


def main():
    global PLACEMENTS
    WORK.mkdir(parents=True, exist_ok=True)
    OUT_DIR.mkdir(parents=True, exist_ok=True)

    x, sr = sf.read(str(MUSIC), dtype="float32", always_2d=True)
    if sr != SR:
        raise RuntimeError(f"expected 48 kHz music, got {sr}")
    drop_onset, drop_center, drop_rise = detect_drop(x, sr)
    mv.BIAS = mv.phase_bias()
    bpm, ph = mv.measure(str(MUSIC), (125.5 * 0.97, 125.5 * 1.03), 0.001)
    beat = 60.0 / bpm
    bar = 4 * beat
    start_offset = drop_onset - FILM_DROP
    music, minfo = build_music(bpm, drop_onset, start_offset, x, sr)
    PLACEMENTS, slots = place_vo()
    vo, plan = build_vo_stem(PLACEMENTS)
    loudnorm = render(music, vo, "v3_jon_mixed_ebm")
    li, tp = lufs(OUT)
    info = sf.info(str(OUT))
    beats = build_beats(bpm, beat, drop_onset, start_offset, BEATS)
    report = {
        "music": {"file": str(MUSIC), "measured_bpm": round(float(bpm), 3),
                  "grid_phase_s": round(float(ph), 4), "beat_s": round(beat, 6),
                  "bar_s": round(bar, 6), "drop_onset_track_s": drop_onset,
                  "drop_center_track_s": drop_center, "drop_rise_db": drop_rise,
                  "film_drop_s": FILM_DROP, "start_offset_s": round(start_offset, 3),
                  **minfo},
        "vo": {"profile": "jon_mixed_v21", "slots": slots, "plan": plan},
        "mix": {"file": str(OUT), "seconds": info.frames / info.samplerate,
                "samplerate": info.samplerate, "channels": info.channels,
                "frames": info.frames, "lufs": li, "true_peak_dbtp": tp,
                "loudnorm_pass1": loudnorm},
        "beats": str(BEATS),
    }
    (OUT_DIR / "report_v3.json").write_text(json.dumps(report, indent=1) + "\n")
    print(json.dumps({"drop_track": drop_onset, "start_offset": round(start_offset, 3),
                      "bpm": round(float(bpm), 3), "lufs": li, "true_peak": tp,
                      "seconds": info.frames / info.samplerate, "mix": str(OUT),
                      "beats": str(BEATS)}, indent=1))


if __name__ == "__main__":
    PLACEMENTS = []
    main()
