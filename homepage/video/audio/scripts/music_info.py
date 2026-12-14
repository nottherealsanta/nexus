#!/usr/bin/env python3
"""Measure BPM, drop time, silent tail and levels of music candidates.

BPM uses comb() from mix_variants.py (reused, not reimplemented).
Run with ../.venv-audio/bin/python.
"""
import json, os, subprocess, sys, tempfile
import numpy as np
import soundfile as sf

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

# mix_variants.py creates 'mixes/work' on import; import from a scratch cwd.
ORIG_CWD = os.getcwd()
os.chdir(tempfile.mkdtemp(prefix='music_info_'))
import mix_variants as mv
import librosa


def analyze(path):
    y, sr = sf.read(path, always_2d=True)
    mono = y.mean(axis=1)
    dur = len(mono) / sr

    # BPM via the shared comb search on the onset envelope.
    ym, sr2 = librosa.load(path, sr=22050, mono=True)
    hop = 64
    env = librosa.onset.onset_strength(y=ym, sr=sr2, hop_length=hop)
    env = env / (env.max() + 1e-9)
    dt = hop / sr2
    _, b0, _ = mv.comb(env, dt, np.arange(90, 170, 0.05))
    _, bpm, _ = mv.comb(env, dt, np.arange(b0 - 0.3, b0 + 0.3, 0.002))

    # RMS envelope (48 kHz, 50 ms windows = 2400 samples).
    win = int(0.05 * sr)
    n = len(mono) // win
    frames = mono[:n * win].reshape(n, win)
    rms = np.sqrt((frames ** 2).mean(axis=1) + 1e-12)
    times = (np.arange(n) + 0.5) * (win / sr)

    # Biggest energy rise: 1 s RMS after vs 1 s before (50 ms resolution, 1 s window).
    k = int(1.0 / (win / sr))
    csum = np.concatenate([[0], np.cumsum((frames ** 2).mean(axis=1))])
    # mean energy in windows [i-k, i) and [i, i+k)
    idx = np.arange(k, n - k)
    before = (csum[idx] - csum[idx - k]) / k
    after = (csum[idx + k] - csum[idx]) / k
    rise_db = 20 * np.log10(np.sqrt(after + 1e-12) / np.sqrt(before + 1e-12))
    # Ignore the first 8 s: the intro fade-in is not the drop.
    rise_db[times[idx] < 8.0] = -np.inf
    bi = int(rise_db.argmax())
    drop_t = float(times[idx[bi]])
    drop_rise = float(rise_db[bi])

    # Silent tail / head: below -55 dBFS for at least 0.5 s.
    thr = 10 ** (-55 / 20)
    loud = np.where(rms > thr)[0]
    lead = float(times[loud[0]]) if len(loud) else 0.0
    tail = float(dur - times[loud[-1]]) if len(loud) else dur

    # Levels.
    peak = float(np.max(np.abs(y)))
    rms_db = float(20 * np.log10(np.sqrt(np.mean(mono ** 2)) + 1e-12))
    r = subprocess.run(['ffmpeg', '-nostats', '-i', path, '-af', 'ebur128=peak=true', '-f', 'null', '-'],
                       capture_output=True, text=True)
    import re
    s = r.stderr[r.stderr.rfind('Summary:'):]
    try:
        lufs = float(re.search(r'I:\s+(-?[\d.]+) LUFS', s).group(1))
    except Exception:
        lufs = None
    return {
        'file': path, 'duration': round(dur, 3), 'sr': sr,
        'bpm': round(float(bpm), 2), 'drop_time': round(drop_t, 2),
        'drop_rise_db': round(drop_rise, 1),
        'tail_silence': round(tail, 2), 'lead_silence': round(lead, 2),
        'peak_dbfs': round(20 * np.log10(peak + 1e-12), 2), 'rms_dbfs': round(rms_db, 2),
        'lufs': lufs,
    }


def highlight(path, drop_t, dur, out, length=30):
    start = max(0.0, drop_t - length / 2)
    if start + length > dur:
        start = max(0.0, dur - length)
    subprocess.run(['ffmpeg', '-y', '-loglevel', 'error', '-ss', f'{start:.2f}', '-t', f'{length}',
                    '-i', path, '-c:a', 'libmp3lame', '-b:a', '192k', out], check=True)
    return start


if __name__ == '__main__':
    import argparse
    ap = argparse.ArgumentParser()
    ap.add_argument('files', nargs='+')
    ap.add_argument('--highlights', metavar='DIR', help='write 30 s mp3 around drop into DIR')
    ap.add_argument('--json', help='write results json')
    args = ap.parse_args()
    results = []
    for p in args.files:
        p = os.path.abspath(os.path.join(ORIG_CWD, p))
        r = analyze(p)
        if args.highlights:
            args.highlights = os.path.abspath(os.path.join(ORIG_CWD, args.highlights))
            os.makedirs(args.highlights, exist_ok=True)
            name = os.path.splitext(os.path.basename(p))[0]
            out = os.path.join(args.highlights, name + '_drop30s.mp3')
            r['highlight'] = out
            r['highlight_start'] = round(highlight(p, r['drop_time'], r['duration'], out), 2)
        results.append(r)
        print(json.dumps(r))
    if args.json:
        with open(os.path.abspath(os.path.join(ORIG_CWD, args.json)), 'w') as f:
            json.dump(results, f, indent=2)
