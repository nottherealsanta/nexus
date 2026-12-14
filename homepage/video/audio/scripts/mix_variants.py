#!/usr/bin/env python3
"""Build the synced audio mixes. Run from homepage/video/audio/ with ../.venv-audio/bin/python.

  1. music: measure BPM (onset-envelope comb search), time-stretch to the 128 BPM edit grid (atempo),
     pick the strongest bar-aligned drop, place it on scene 2 (9.84375 s), loop bar-aligned to cover the film.
  2. voice: place each scene's VO so it ends where nina's ends (clamped to the scene), atempo <= 1.08 if needed.
  3. mix: duck music under VO, add SFX, alimiter + two-pass loudnorm -15 LUFS / TP -1.5.
Reports go to mixes/report.json.
"""
import json, re, subprocess, sys, os
import numpy as np
import soundfile as sf
import librosa

SR = 48000
DUR = 145.78125
NS = round(DUR * SR)
BEAT = 60 / 128
DROP_AT = 9.84375
SCENE_START = [0, 9.84375, 30.9375, 43.125, 64.21875, 77.34375, 93.28125, 102.1875, 114.375, 134.53125]
SCENE_END = SCENE_START[1:] + [DUR]
VO_OFFSET = 0.46875
SFX = [(0.47, 'impact_2', .42), (2.32, 'whoosh_1', .34), (9.81, 'whoosh_1', .34), (43.10, 'whoosh_2', .34),
       (77.31, 'whoosh_2', .34), (114.34, 'whoosh_1', .34), (132.50, 'riser_1', .46), (134.50, 'impact_1', .64)]
PROMPT_BPM = {'a': 126, 'b': 124, 'c': 128, 'd': 118, 'e': 172}
MIXES = [('c', 'nina'), ('d', 'jon'), ('e', 'maya'), ('b', 'sofia'), ('a', 'nina'), ('b', 'maya'), ('e', 'jon'), ('a', 'sofia')]
OUT = 'mixes'
BIAS = 0.0
MEAS_BIAS = 0.0
os.makedirs(OUT + '/work', exist_ok=True)


def sh(args):
    r = subprocess.run(args, capture_output=True, text=True)
    if r.returncode:
        raise RuntimeError(r.stderr[-2000:])
    return r.stderr


def lufs(path):
    o = sh(['ffmpeg', '-nostats', '-i', path, '-af', 'ebur128=peak=true', '-f', 'null', '-'])
    s = o[o.rfind('Summary:'):]
    return float(re.search(r'I:\s+(-?[\d.]+) LUFS', s).group(1)), float(re.search(r'Peak:\s+(-?[\d.]+) dBFS', s).group(1))


def comb(env, dt, bpms, nsec=140):
    best = (-1, 0, 0)
    t_env = np.arange(len(env)) * dt
    for bpm in bpms:
        p = 60 / bpm
        n = int(nsec / p)
        j = np.arange(n) * p
        phs = np.arange(0, p, 0.004)
        times = phs[:, None] + j[None, :]
        sc = np.interp(times, t_env, env).mean(axis=1)
        i = int(sc.argmax())
        if sc[i] > best[0]:
            best = (sc[i], bpm, phs[i])
    return best


def lowpass(y, sr, fc=200):
    from scipy.signal import butter, sosfilt
    return sosfilt(butter(4, fc, 'low', fs=sr, output='sos'), y)


def low_env(path):
    y, sr = librosa.load(path, sr=22050, mono=True)
    hop = 64
    e = librosa.onset.onset_strength(y=lowpass(y, sr).astype(np.float32), sr=sr, hop_length=hop)
    return e / (e.max() + 1e-9), hop / sr


def phase_low(env, dt, bpm):
    p = 60 / bpm
    t_env = np.arange(len(env)) * dt
    j = np.arange(int(140 / p)) * p
    phs = np.arange(0, p, 0.001)
    sc = np.interp(phs[:, None] + j[None, :], t_env, env).mean(axis=1)
    off = np.interp(((phs + p / 2) % p)[:, None] + j[None, :], t_env, env).mean(axis=1)
    return float(phs[int((sc - 0.5 * off).argmax())])


def phase_bias():
    # the envelope detector lags the true onset; calibrate on a synthetic kick-only track
    t = np.arange(int(0.15 * SR)) / SR
    kick = (np.sin(2 * np.pi * (50 + 100 * np.exp(-30 * t)) * t) * np.exp(-20 * t)).astype(np.float32)
    x = np.zeros(150 * SR, dtype=np.float32)
    p = 60 / 128
    for j in range(int(148 / p)):
        i = int((0.1 + j * p) * SR)
        x[i:i + len(kick)] += kick
    sf.write('/tmp/_kick.wav', np.stack([x, x], 1), SR)
    env, dt = low_env('/tmp/_kick.wav')
    return (phase_low(env, dt, 128.0) - 0.1 + p / 2) % p - p / 2


def meas_bias():
    t = np.arange(int(0.15 * SR)) / SR
    kick = (np.sin(2 * np.pi * (50 + 100 * np.exp(-30 * t)) * t) * np.exp(-20 * t)).astype(np.float32)
    x = np.zeros(110 * SR, dtype=np.float32)
    for j in range(-4, 200):
        i = int((DROP_AT + j * BEAT) * SR)
        if i >= 0:
            x[i:i + len(kick)] += kick
    return mode_dev(kick_dev(x, BEAT))


def measure(path, target_band, fine=0.002):
    y, sr = librosa.load(path, sr=22050, mono=True)
    hop = 64
    env = librosa.onset.onset_strength(y=y, sr=sr, hop_length=hop)
    env = env / (env.max() + 1e-9)
    dt = hop / sr
    lo, hi = target_band
    _, b0, _ = comb(env, dt, np.arange(lo, hi, 0.05))
    sc, bpm, ph = comb(env, dt, np.arange(b0 - 0.3, b0 + 0.3, fine))
    lenv, ldt = low_env(path)
    ph = (phase_low(lenv, ldt, bpm) - BIAS) % (60 / bpm)
    return bpm, ph


def mode_dev(devs):
    if not devs:
        return 0.0
    a = np.array(devs)
    h, edges = np.histogram(a, bins=np.arange(-0.042, 0.0421, 0.004))
    c = (edges[h.argmax()] + edges[h.argmax() + 1]) / 2
    return float(a[np.abs(a - c) <= 0.006].mean())


def drop_onset(m):
    e = np.sqrt(np.convolve(m ** 2, np.ones(96) / 96, 'same'))
    lg = 20 * np.log10(e + 1e-4)
    a, b = int((DROP_AT - 0.06) * SR), int((DROP_AT + 0.06) * SR)
    span = 192
    rise = lg[a + span // 2:b + span // 2] - lg[a - span // 2:b - span // 2]
    i = int(rise.argmax())
    return (a + i) / SR - DROP_AT, float(rise[i])


def kick_dev(m, beat):
    """Median deviation (ms) of the detected low-band transient from the beat grid anchored at the drop."""
    lp = lowpass(m, SR, 150)
    e = np.sqrt(np.convolve(lp ** 2, np.ones(240) / 240, 'same'))
    d = np.diff(e, prepend=0)
    devs = []
    for k in range(-4, 40):
        c = DROP_AT + k * beat
        if c < 0.1 or c > 100:
            continue
        a, b = int((c - 0.04) * SR), int((c + 0.04) * SR)
        w = d[a:b]
        if w.max() < 0.3 * np.percentile(d[:int(60 * SR)], 99.5):
            continue
        devs.append((a + int(np.argmax(w))) / SR - c)
    return devs


def stretch(src, dst, tempo):
    sh(['ffmpeg', '-y', '-v', 'error', '-i', src, '-af', f'atempo={tempo:.8f}', '-ar', str(SR), '-ac', '2', dst])


def rms_series(x, win, hop):
    m = x.mean(axis=1) if x.ndim > 1 else x
    n = (len(m) - win) // hop
    return np.array([np.sqrt(np.mean(m[i * hop:i * hop + win] ** 2)) for i in range(n)])


def prep_music(k):
    target = 128 * 4 / 3 if k == 'e' else 128
    band = (PROMPT_BPM[k] * 0.93, PROMPT_BPM[k] * 1.07)
    src = f'music_{k}.wav'
    bpm0, _ = measure(src, band)
    tempo = target / bpm0
    dst = f'{OUT}/work/music_{k}_stretched.wav'
    stretch(src, dst, tempo)
    bpm1, ph = measure(dst, (target - 1, target + 1), 0.001)
    if abs(bpm1 - target) > 0.01:
        tempo2 = target / bpm1
        stretch(src, dst, tempo * tempo2)
        tempo *= tempo2
        bpm1, ph = measure(dst, (target - 1, target + 1), 0.001)
    x, sr = sf.read(dst, dtype='float32')
    assert sr == SR
    beat = 60 / bpm1
    bar = 4 * beat
    # usable end: last 1 s window still within -6 dB of the median level
    hop = SR // 4
    r = rms_series(x, SR, hop)
    good = np.where(r > 0.5 * np.median(r))[0]
    usable_end = (good[-1] * hop + SR) / SR
    # candidate downbeats: every beat on the grid, scored by the level jump into the next 2 bars
    beats = np.arange(ph, usable_end - 2 * bar, beat)
    beats = beats[(beats >= DROP_AT - 1e-6) & (beats <= 40)]
    best = None
    for t in beats:
        a = x[int((t - 2 * bar) * SR):int(t * SR)]
        b = x[int(t * SR):int((t + 2 * bar) * SR)]
        if len(a) < SR or len(b) < SR:
            continue
        ra, rb = np.sqrt(np.mean(a ** 2)), np.sqrt(np.mean(b ** 2))
        # onset energy right at the downbeat (kick/crash transient)
        c = x[int(t * SR):int((t + 0.06) * SR)]
        score = 20 * np.log10((rb + 1e-6) / (ra + 1e-6)) + 6 * np.sqrt(np.mean(c ** 2)) / (rb + 1e-6)
        if t + 0.001 < bar * 2 + ph:
            continue
        if best is None or score > best[0]:
            best = (score, t)
    D = best[1]
    loop_len = 16 * beat
    E = D + loop_len * np.floor((usable_end - D) / loop_len)
    S = D - DROP_AT
    # assemble
    loop = round(16 * beat * SR)
    xf = int(0.03 * SR)

    def assemble(shift):
        dn = round(D * SR) + shift
        sn = dn - round(DROP_AT * SR)
        en = round(E * SR) + shift
        en = dn + loop * ((en - dn) // loop)
        out = [x[sn:en]]
        n_have = en - sn
        while n_have < NS + SR:
            seg = x[dn:en].copy()
            tail = x[en:en + xf]
            w = np.linspace(0, 1, xf)[:, None]
            if len(tail) == xf:
                seg[:xf] = seg[:xf] * w ** 0.5 + tail * (1 - w) ** 0.5
            out.append(seg)
            n_have += len(seg)
        return np.concatenate(out)[:NS], en - sn < NS

    # nudge so the sharpest level rise near the drop lands on 9.84375 s (twice: it converges in one step)
    shift = 0
    nudge = 0.0
    for _ in range(2):
        m, looped = assemble(shift)
        dev, strength = drop_onset(m.mean(axis=1))
        if _ == 0:
            nudge = dev
        shift += round(dev * SR)
    m, looped = assemble(shift)
    dev, strength = drop_onset(m.mean(axis=1))
    sf.write(f'{OUT}/work/music_{k}_placed.wav', m, SR, subtype='FLOAT')
    onset_dev = dev
    first = nudge
    return {'prompt_bpm': PROMPT_BPM[k], 'measured_bpm': round(bpm0, 3), 'target_bpm': round(target, 3),
            'atempo': round(tempo, 6), 'bpm_after_stretch': round(bpm1, 3), 'grid_phase_s': round(ph, 4),
            'drop_in_stretched_s': round(D, 4), 'start_offset_s': round(S, 4), 'loop_end_s': round(E, 4),
            'usable_end_s': round(usable_end, 2), 'drop_score': round(float(best[0]), 2),
            'looped': bool(looped), 'nudge_ms': round(first * 1000, 1), 'drop_onset_dev_ms': round(onset_dev * 1000, 1),
            'drop_rise_db': round(strength, 1)}


def vo_scene_gain(path):
    li, _ = lufs(path)
    return li


def prep_voice(v, nina_dur):
    d = 'vo' if v == 'nina' else f'vo/{v}'
    plan = []
    stem = np.zeros((NS, 2), dtype=np.float32)
    for i in range(10):
        n = f'{i + 1:02d}'
        f = f'{d}/{n}.wav'
        dur = float(subprocess.check_output(['ffprobe', '-v', 'error', '-show_entries', 'format=duration', '-of', 'csv=p=0', f]))
        s0, s1 = SCENE_START[i], SCENE_END[i]
        ref_end = s0 + VO_OFFSET + nina_dur[n]
        start = ref_end - dur
        tempo = 1.0
        if start < s0 + 0.1:
            start = s0 + 0.1
        latest = s1 - 0.3
        overrun = 0.0
        if start + dur > latest:
            need = dur / (latest - start)
            tempo = min(need, 1.08)
            overrun = max(0.0, start + dur / tempo - latest)
        tmp = f'{OUT}/work/vo_{v}_{n}.wav'
        sh(['ffmpeg', '-y', '-v', 'error', '-i', f, '-af', f'atempo={tempo:.6f}' if tempo != 1 else 'anull', '-ar', str(SR), '-ac', '2', tmp])
        li, _ = lufs(tmp)
        gain = 10 ** ((-16.0 - li) / 20)
        x, _ = sf.read(tmp, dtype='float32')
        x = x * gain
        pk = np.abs(x).max()
        if pk > 0.9:
            x *= 0.9 / pk
        i0 = round(start * SR)
        stem[i0:i0 + len(x)] += x[:NS - i0]
        mono = np.abs(x).max(axis=1)
        onset = float(np.argmax(mono > 0.01)) / SR
        plan.append({'scene': n, 'start': round(start, 3), 'end': round(start + len(x) / SR, 3), 'tempo': round(tempo, 4),
                     'overrun_s': round(overrun, 3), 'src_onset_s': round(onset, 3), 'vo_lufs_in': round(li, 1)})
    sf.write(f'{OUT}/work/vo_{v}_stem.wav', stem, SR, subtype='FLOAT')
    return plan


def detect_onsets(v, plan):
    stem, _ = sf.read(f'{OUT}/work/vo_{v}_stem.wav', dtype='float32')
    mono = np.abs(stem).max(axis=1)
    errs = []
    for p, s0, s1 in zip(plan, SCENE_START, SCENE_END):
        a, b = int(s0 * SR), int(s1 * SR)
        idx = np.argmax(mono[a:b] > 0.01)
        det = s0 + idx / SR
        exp = p['start'] + p['src_onset_s'] / p['tempo']
        errs.append(round((det - exp) * 1000, 1))
    return errs


def sfx_stem():
    stem = np.zeros((NS, 2), dtype=np.float32)
    for t, name, g in SFX:
        tmp = f'{OUT}/work/sfx_{name}.wav'
        sh(['ffmpeg', '-y', '-v', 'error', '-i', f'sfx/{name}.wav', '-ar', str(SR), '-ac', '2', tmp])
        x, _ = sf.read(tmp, dtype='float32')
        i0 = round(t * SR)
        stem[i0:i0 + len(x)] += x[:NS - i0] * g
    return stem


def duck_curve(plan, ramp=0.25):
    t = np.arange(NS) / SR
    deepest = np.zeros(NS)
    for i, p in enumerate(plan):
        duck = 10 ** ((-10 if i == 0 else -20) / 20)
        a = p['start'] - 0.06
        b = p['end'] + 0.14
        term = (1 - duck) * np.clip((t - a) / ramp, 0, 1) * np.clip((b - t) / ramp, 0, 1)
        deepest = np.maximum(deepest, term)
    return (1 - deepest).astype(np.float32)


def render(k, v, plan, sfx):
    m, _ = sf.read(f'{OUT}/work/music_{k}_placed.wav', dtype='float32')
    vo, _ = sf.read(f'{OUT}/work/vo_{v}_stem.wav', dtype='float32')
    t = np.arange(NS) / SR
    m = m * duck_curve(plan)[:, None]
    m *= np.clip((DUR - t) / 2.0, 0, 1)[:, None]
    mix = np.clip(m + vo + sfx, -4, 4).astype(np.float32)
    raw = f'{OUT}/work/raw_{k}_{v}.wav'
    sf.write(raw, mix, SR, subtype='FLOAT')
    o = sh(['ffmpeg', '-nostats', '-i', raw, '-af', 'loudnorm=I=-15:TP=-1.5:LRA=11:print_format=json', '-f', 'null', '-'])
    j = json.loads(o[o.rfind('{'):o.rfind('}') + 1])
    out = f'{OUT}/mix_{k}_{v}.wav'
    sh(['ffmpeg', '-y', '-v', 'error', '-i', raw, '-af',
        f"loudnorm=I=-15:TP=-1.5:LRA=11:measured_I={j['input_i']}:measured_TP={j['input_tp']}:measured_LRA={j['input_lra']}:"
        f"measured_thresh={j['input_thresh']}:offset={j['target_offset']}:linear=true,alimiter=limit=0.82:level=disabled,"
        f"aresample=48000,apad=whole_dur={DUR},atrim=0:{DUR}", '-ar', str(SR), '-ac', '2', '-c:a', 'pcm_s24le', out])
    y, _ = sf.read(out, dtype='float64', always_2d=True)
    y = y[:NS] if len(y) >= NS else np.pad(y, ((0, NS - len(y)), (0, 0)))
    sf.write(out, y, SR, subtype='PCM_24')
    li, tp = lufs(out)
    info = sf.info(out)
    return {'file': out, 'lufs': li, 'true_peak_dbtp': tp, 'seconds': info.frames / info.samplerate,
            'frames': info.frames, 'samplerate': info.samplerate, 'channels': info.channels}


def main():
    global BIAS, MEAS_BIAS
    BIAS = phase_bias()
    MEAS_BIAS = meas_bias()
    print('detector bias', BIAS)
    nina = json.load(open('vo/durations.json'))
    only = sys.argv[1:]
    music = {k: prep_music(k) for k in 'abcde'}
    voices = {}
    for v in ['nina', 'jon', 'sofia', 'maya']:
        plan = prep_voice(v, nina)
        voices[v] = {'plan': plan, 'onset_err_ms': detect_onsets(v, plan)}
    sfx = sfx_stem()
    mixes = {}
    for k, v in MIXES:
        mixes[f'{k}_{v}'] = render(k, v, voices[v]['plan'], sfx)
        print(k, v, mixes[f'{k}_{v}']['lufs'], mixes[f'{k}_{v}']['true_peak_dbtp'], flush=True)
    json.dump({'music': music, 'voices': voices, 'mixes': mixes}, open(f'{OUT}/report.json', 'w'), indent=1)


if __name__ == '__main__':
    main()
