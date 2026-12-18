# Manager voice: Smart Turn v3.2 vs TurnSense end-of-turn (2026-12-18)

## Model

- Repository: `pipecat-ai/smart-turn-v3`, revision `f766f81d3cfdf7737ac64aad813d91bbfd56bf93`
- Latest v3.x files in the repository: `smart-turn-v3.2-cpu.onnx` (int8, 8,679,182 bytes) and
  `smart-turn-v3.2-gpu.onnx` (fp32, 32,411,198 bytes), both downloaded into the Hugging Face cache.
- Licence: BSD-2-Clause (`license: bsd-2-clause` on the model card).
- Inference follows the reference `inference.py` / `audio_utils.py`: pad/truncate audio to the last 8 s
  (zeros at the beginning), `WhisperFeatureExtractor(chunk_length=8)` with `padding="max_length"`,
  `max_length=128000`, `truncation=True`, `do_normalize=True`, ONNX CPU sequential session with one
  inter-op thread, probability threshold 0.5 (overridable with `LFM_SMARTTURN_THRESHOLD`).

## Evaluation method

`evals/turn_eval.py` replays suite 17 (`evals/suites/17-end-of-turn.json`, 40 incomplete mid-sentence
pauses with 0.5–1.5 s silence and continuations, 40 complete utterances across Libra voices) plus the
10 user recordings as complete items (90 items total: 40 incomplete, 50 complete). The external WAVs
used by `checks/check_turn_detector.py` were not present on this machine (`LFM_TEST_WAVS` and its
default directory are absent), so they were not included.

The replay is a Python port of `nexus-voice/src/turn.rs`: 20 ms RMS frames, noise-floor calibration,
380 ms pause check (`CHECK_AFTER = 19`), 2.5 s fallback (`FALLBACK = 125`), and the same audio window
truncation. Classifiers are invoked **in-process** with the same `classify()` and thresholds the
`/turn-check` endpoint uses (TurnSense 0.60; Smart Turn `LFM_SMARTTURN_THRESHOLD`, default 0.5), avoiding
the heavy audio server while producing identical classification decisions. Fixtures use 0.8 s of
prepended silence for calibration and 3.0 s of trailing silence; the incomplete fixtures' speech and
continuations were trimmed of TTS edge silence before inserting the specified pause.

## Results

| Classifier | Premature cut-off | End-of-turn latency median / p90 | Fallback (2.5 s) | Inference median / p90 |
|---|---:|---:|---:|---:|
| TurnSense 1.1 int8 | 15.0% (6/40) | 0.380 s / 2.500 s | 28.9% (26/90) | 21.3 ms / 49.3 ms |
| Smart Turn v3.2 int8 | 57.5% (23/40) | 0.380 s / 0.380 s | 4.4% (4/90) | 10.0 ms / 10.5 ms |
| Smart Turn v3.2 fp32 | 57.5% (23/40) | 0.380 s / 0.380 s | 6.7% (6/90) | 9.6 ms / 12.8 ms |

Latency is measured from the end of the last loud speech frame to the capture-ending decision.
Inference time is the full CPU `classify()` call (including Whisper feature extraction for Smart Turn).

Threshold sweep for Smart Turn (premature / fallback out of 40 / 90):

| Threshold | int8 premature | int8 fallback | fp32 premature | fp32 fallback |
|---:|---:|---:|---:|---:|
| 0.50 | 23 | 4 | 23 | 6 |
| 0.70 | 20 | 8 | 21 | 8 |
| 0.80 | 17 | 12 | 19 | 9 |
| 0.90 | 13 | 16 | 16 | 13 |
| 0.95 | 10 | 26 | 11 | 27 |
| 0.99 | 0 | 90 | 0 | 84 |

## Per-item failures

### TurnSense (threshold 0.60)

- Premature cut-off (6): `eot-inc-07`, `eot-inc-17`, `eot-inc-27`, `eot-inc-34`, `eot-inc-36`, `eot-inc-37`.
- Fallback (26): `eot-inc-06`, `eot-inc-08`, `eot-inc-11`, `eot-inc-13`, `eot-inc-20`, `eot-inc-23`,
  `eot-inc-28`, `eot-inc-31`, `eot-inc-32`, `eot-inc-33`, `eot-inc-38`, `eot-com-05`, `eot-com-08`,
  `eot-com-10`, `eot-com-15`, `eot-com-16`, `eot-com-19`, `eot-com-28`, `eot-com-30`, `eot-com-32`,
  `eot-com-33`, `eot-com-36`, `eot-com-40`, `user-chat-bye2`, `user-chat-hi`, `user-chat-laugh`.
- Complete items with latency > 0.8 s (15): `eot-com-05` 2.50 s, `eot-com-08` 2.50 s, `eot-com-10`
  2.50 s, `eot-com-15` 2.50 s, `eot-com-16` 2.44 s, `eot-com-19` 2.50 s, `eot-com-28` 2.50 s,
  `eot-com-30` 2.50 s, `eot-com-32` 2.32 s, `eot-com-33` 2.42 s, `eot-com-36` 2.50 s, `eot-com-40`
  2.50 s, `user-chat-bye2` 1.20 s, `user-chat-hi` 2.50 s, `user-chat-laugh` 2.50 s.

### Smart Turn v3.2 int8 (threshold 0.50)

- Premature cut-off (23): `eot-inc-01`, `eot-inc-05`, `eot-inc-07`, `eot-inc-09`, `eot-inc-12`,
  `eot-inc-14`, `eot-inc-15`, `eot-inc-16`, `eot-inc-17`, `eot-inc-23`, `eot-inc-24`, `eot-inc-25`,
  `eot-inc-27`, `eot-inc-29`, `eot-inc-30`, `eot-inc-31`, `eot-inc-33`, `eot-inc-34`, `eot-inc-35`,
  `eot-inc-36`, `eot-inc-37`, `eot-inc-38`, `eot-inc-40`.
- Fallback (4): `eot-inc-13`, `eot-inc-19`, `eot-inc-32`, `eot-com-10`.
- Complete items with latency > 0.8 s (1): `eot-com-10` 2.50 s.

### Smart Turn v3.2 fp32 (threshold 0.50)

- Premature cut-off (23): `eot-inc-01`, `eot-inc-03`, `eot-inc-05`, `eot-inc-07`, `eot-inc-09`,
  `eot-inc-12`, `eot-inc-14`, `eot-inc-15`, `eot-inc-16`, `eot-inc-17`, `eot-inc-20`, `eot-inc-23`,
  `eot-inc-24`, `eot-inc-25`, `eot-inc-29`, `eot-inc-30`, `eot-inc-31`, `eot-inc-33`, `eot-inc-34`,
  `eot-inc-35`, `eot-inc-36`, `eot-inc-38`, `eot-inc-40`.
- Fallback (6): `eot-inc-19`, `eot-inc-32`, `eot-inc-37`, `eot-com-10`, `user-chat-hi`, `user-chat-thanks`.
- Complete items with latency > 0.8 s (2): `eot-com-10` 2.50 s, `user-chat-hi` 2.50 s,
  `user-chat-thanks` 2.32 s.

## Recommendation

Do not adopt Smart Turn v3.2 as the default on this evidence. It is faster and times out far less often
than TurnSense, but it cut off 57.5% of the incomplete fixtures during a 0.5–1.5 s pause versus 15.0%
for TurnSense, and raising the threshold does not close the gap without pushing fallback back above
TurnSense (at 0.95: 25–27.5% premature, 29–30% fallback). Keep `turnsense` as the default and keep
Smart Turn selectable via `LFM_TURN=smartturn` / `--turn smartturn` for further testing on natural
human pauses; if revisited, evaluate with human-recorded mid-sentence pauses rather than TTS fragments
and consider a threshold around 0.9 as a starting point.
