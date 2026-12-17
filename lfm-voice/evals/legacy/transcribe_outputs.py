#!/usr/bin/env python3
"""Re-transcribe every returned PCM WAV with the same Cohere model offline; compute WER and WPM."""
from __future__ import annotations
import json, os, re, time, wave
from pathlib import Path
import numpy as np
from scipy.signal import resample_poly

os.environ.setdefault('HF_HUB_OFFLINE', '1')
os.environ.setdefault('HF_HUB_DISABLE_TELEMETRY', '1')
from huggingface_hub import snapshot_download
from mlx_audio.stt import load as load_stt

OUT = Path('/tmp/voice-e2e')
COHERE_MODEL_ID = 'mlx-community/cohere-transcribe-2.0-nano-8bit'
COHERE_REVISION = 'a672c2ff33b580749bd81473b4526a1a0b021e9f'


def norm_words_raw(text):
    text = (text or '').lower()
    text = text.replace('’', "'")
    text = re.sub(r"[^a-z0-9']+", ' ', text)
    return [w.strip("'") for w in text.split() if w.strip("'")]

_SMALL = {'zero': '0', 'one': '1', 'two': '2', 'three': '3', 'four': '4', 'five': '5',
          'six': '6', 'seven': '7', 'eight': '8', 'nine': '9', 'ten': '10', 'eleven': '11',
          'twelve': '12', 'thirteen': '13', 'fourteen': '14', 'fifteen': '15', 'sixteen': '16',
          'seventeen': '17', 'eighteen': '18', 'nineteen': '19'}
_TENS = {'twenty': 20, 'thirty': 30, 'forty': 40, 'fifty': 50, 'sixty': 60, 'seventy': 70,
         'eighty': 80, 'ninety': 90}

def norm_words(text):
    raw = norm_words_raw(text)
    out = []
    i = 0
    while i < len(raw):
        w = raw[i]
        if w in _TENS and i + 1 < len(raw) and raw[i + 1] in _SMALL and int(_SMALL[raw[i + 1]]) < 10:
            out.append(str(_TENS[w] + int(_SMALL[raw[i + 1]])))
            i += 2
            continue
        if w in _TENS:
            out.append(str(_TENS[w]))
        elif w in _SMALL and w != 'one' or w == 'one':
            # Keep the article-like 'one' canonical too; both sides use the same rule.
            out.append(_SMALL[w])
        elif re.fullmatch(r'\d+', w):
            out.append(str(int(w)))
        else:
            out.append(w)
        i += 1
    return out


def wer(ref, hyp):
    r = norm_words(ref)
    h = norm_words(hyp)
    if not r:
        return None
    prev = list(range(len(h) + 1))
    for i, rw in enumerate(r, 1):
        cur = [i] + [0] * len(h)
        for j, hw in enumerate(h, 1):
            cost = 0 if rw == hw else 1
            cur[j] = min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + cost)
        prev = cur
    return prev[len(h)] / len(r)


def load_wav(path):
    with wave.open(str(path)) as w:
        rate = w.getframerate()
        assert w.getnchannels() == 1 and w.getsampwidth() == 2, path
        x = np.frombuffer(w.readframes(w.getnframes()), dtype='<i2').astype(np.float32) / 32768.0
    return x, rate


def main():
    t0 = time.time()
    model_path = snapshot_download(COHERE_MODEL_ID, revision=COHERE_REVISION)
    asr = load_stt(str(model_path))
    cache = {}
    files = ['results.json', 'results_extra.json']
    for fname in files:
        p = OUT / fname
        if not p.exists():
            continue
        data = json.loads(p.read_text())
        for row in data.get('turns', []):
            wav = row.get('output_wav')
            if not wav or not Path(wav).exists():
                continue
            if wav not in cache:
                x, rate = load_wav(wav)
                if rate != 16000:
                    # 24000 -> 16000
                    x = resample_poly(x, 16000, rate).astype(np.float32)
                hyp = asr.generate(np.asarray(x, dtype=np.float32), language='en').text.strip()
                cache[wav] = hyp
            hyp = cache[wav]
            ref = row.get('spoken_text') or row.get('done_text') or ''
            row['heard_back'] = hyp
            row['wer_raw'] = None if not norm_words_raw(ref) else round(wer(ref, hyp), 4)
            row['wer'] = None if not norm_words(ref) else round(wer(ref, hyp), 4)
            dur = row.get('audio_duration_s') or 0
            words = len(norm_words(ref))
            row['wpm'] = round(words / dur * 60, 1) if dur > 0 and words else None
            row['residual_words'] = abs(len(norm_words(ref)) - len(norm_words(hyp)))
        # Aggregate per file
        vals = [r['wer'] for r in data.get('turns', []) if r.get('wer') is not None and r.get('audio_bytes', 0) > 0]
        wers = [r for r in data.get('turns', []) if r.get('wer') is not None and r.get('audio_bytes', 0) > 0]
        wpms = [r['wpm'] for r in data.get('turns', []) if r.get('wpm') is not None and r.get('audio_duration_s', 0) >= 0.5]
        words_total = sum(len(norm_words(r.get('spoken_text') or r.get('done_text') or '')) for r in wers)
        dur_total = sum(r.get('audio_duration_s') or 0 for r in wers)
        data['transcription_summary'] = {
            'turns_transcribed': len(wers),
            'mean_wer': round(sum(vals) / len(vals), 4) if vals else None,
            'median_wer': round(sorted(vals)[len(vals) // 2], 4) if vals else None,
            'aggregate_wer': round(sum(vals) / len(vals), 4) if vals else None,
            'turns_wer_0': sum(1 for v in vals if v == 0),
            'turns_wer_gt_0_25': sum(1 for v in vals if v > 0.25),
            'median_wpm': round(sorted(wpms)[len(wpms) // 2], 1) if wpms else None,
            'aggregate_wpm': round(words_total / dur_total * 60, 1) if dur_total else None,
        }
        p.write_text(json.dumps(data, indent=2))
        print(fname, data['transcription_summary'], f'{time.time()-t0:.1f}s', flush=True)
    print('unique wavs transcribed', len(cache))


if __name__ == '__main__':
    main()
