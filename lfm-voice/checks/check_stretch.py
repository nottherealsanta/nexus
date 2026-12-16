"""Offline check for the streaming WSOLA speech time-stretcher."""

import numpy as np

from lfm_voice.stretch import TimeStretcher

RATE_SPS = 24000
DURATION = 3.0
SPEED = 1.5
t = np.arange(int(RATE_SPS * DURATION)) / RATE_SPS
signal = (0.5 * np.sin(2 * np.pi * 220 * t)
          + 0.2 * np.sin(2 * np.pi * 440 * t)
          + 0.1 * np.sin(2 * np.pi * 660 * t)).astype(np.float32)


def dominant_hz(samples, sr):
    spectrum = np.abs(np.fft.rfft(samples * np.hanning(len(samples))))
    freqs = np.fft.rfftfreq(len(samples), 1 / sr)
    return float(freqs[np.argmax(spectrum)])


def run(chunk_sizes, speed=SPEED):
    stretcher = TimeStretcher(speed, RATE_SPS)
    outputs, cuts, pos = [], [], 0
    i = 0
    while pos < len(signal):
        size = chunk_sizes[i % len(chunk_sizes)]
        i += 1
        chunk = signal[pos:pos + size]
        pos += len(chunk)
        out = stretcher.process(chunk, final=False)
        outputs.append(out)
        cuts.append(sum(len(o) for o in outputs))
    tail = stretcher.process(np.zeros(0, np.float32), final=True)
    outputs.append(tail)
    return np.concatenate(outputs), [c for c in cuts if 0 < c < sum(len(o) for o in outputs)]


one_shot, _ = run([len(signal)])
chunked, joins = run([137, 2048, 511, 900, 3333, 77])

expected = len(signal) / SPEED
err = abs(len(chunked) - expected) / expected
print(f"one-shot length: {len(one_shot)} samples; chunked: {len(chunked)}; expected ~{expected:.1f} (err {err:.3%})")
assert err <= 0.03
assert abs(len(chunked) - len(one_shot)) <= 2
pitch_in = dominant_hz(signal, RATE_SPS)
pitch_out = dominant_hz(chunked, RATE_SPS)
pitch_err = abs(pitch_out - pitch_in) / pitch_in
print(f"dominant pitch: in {pitch_in:.1f} Hz, out {pitch_out:.1f} Hz (err {pitch_err:.3%})")
assert pitch_err <= 0.03

expected_pitch = 220.0
assert abs(pitch_out - expected_pitch) / expected_pitch <= 0.03

max_jump = float(np.max(np.abs(np.diff(chunked))))
join_jumps = [float(abs(chunked[j] - chunked[j - 1])) for j in joins if 0 < j < len(chunked)]
worst_join = max(join_jumps) if join_jumps else 0.0
print(f"max adjacent jump: {max_jump:.4f}; worst at chunk join: {worst_join:.4f}")
assert worst_join <= max(0.05, max_jump * 1.5)

# Rate 1.0 is an exact pass-through, including through the final flush.
passthrough = TimeStretcher(1.0, RATE_SPS)
parts = [passthrough.process(signal[:1000]), passthrough.process(signal[1000:]), passthrough.process(np.zeros(0, np.float32), final=True)]
assert np.array_equal(np.concatenate(parts), signal)
print("PASS")
