# Manager voice: Smart Turn v3.2 vs TurnSense end-of-turn (2026-12-18)

## Models

- Turn classifier: `pipecat-ai/smart-turn-v3`, revision `f766f81d3cfdf7737ac64aad813d91bbfd56bf93`,
  latest v3.x files `smart-turn-v3.2-cpu.onnx` (int8, 8,679,182 bytes) and `smart-turn-v3.2-gpu.onnx`
  (fp32, 32,411,198 bytes), downloaded into the Hugging Face cache. Licence: BSD-2-Clause.
  Inference follows the reference `inference.py` / `audio_utils.py`: pad/truncate to the last 8 s
  (zeros at the beginning), `WhisperFeatureExtractor(chunk_length=8)`, `padding="max_length"`,
  `max_length=128000`, `truncation=True`, `do_normalize=True`, ONNX CPU sequential session.
- Splicing timestamps: `openai/whisper-base.en`, revision
  `911407f4214e0e1d82085af863093ec0b66f9cd6` (Apache-2.0), `transformers` ASR pipeline with
  `return_timestamps="word"` on CPU, downloaded into the Hugging Face cache.

## Evaluation method

`evals/turn_eval.py` replays suite 17 (`evals/suites/17-end-of-turn.json`, 40 incomplete mid-sentence
pauses with 0.5–1.5 s silence and continuations, 40 complete utterances across Libra voices) plus the
10 user recordings as complete items (50 complete items). The external WAVs used by
`checks/check_turn_detector.py` were not present on this machine, so they were not included.

Two incomplete fixture sets are measured:

- **Standalone** (40 items): `pre` and `continuation` synthesized separately, so `pre` gets
  sentence-final TTS prosody (the biased set from the first run).
- **Spliced** (38 items; 2 skipped: `eot-inc-12`, `eot-inc-39` because ASR word alignment failed): for
  each item the full sentence `pre + " " + continuation` is synthesized as one Libra utterance with the
  same voice, word timestamps locate the end of the last word of `pre`, and `pause_s` silence plus the
  remainder are spliced in. Spliced WAVs and metadata are cached under `evals/out/spliced/`
  (gitignored).

Spliced pre-segment duration vs standalone (trimmed speech before the inserted pause): standalone mean
1.065 s, median 1.020 s, range 0.580–2.000 s; spliced mean 0.727 s, median 0.690 s, range
0.400–1.400 s. The shorter spliced pre segment is expected because mid-sentence words are spoken faster
and the pause cuts directly at the word boundary without final-syllable lengthening. Example cut points:

- `eot-inc-01` `"Can you open the"`: cut at 0.680 s, spliced pre 0.660 s, standalone pre 0.860 s.
- `eot-inc-02` `"Tell me about"`: cut at 0.540 s, spliced pre 0.520 s, standalone pre 0.700 s.
- `eot-inc-03` `"I need you to"`: cut at 0.740 s, spliced pre 0.500 s, standalone pre 0.940 s.

The replay is a Python port of `nexus-voice/src/turn.rs`: 20 ms RMS frames, noise-floor calibration,
380 ms pause check (`CHECK_AFTER = 19`), 2.5 s fallback (`FALLBACK = 125`), and the same audio-window
truncation. Classifiers are invoked **in-process** with the same `classify()` and thresholds as
`/turn-check` (TurnSense 0.60; Smart Turn `LFM_SMARTTURN_THRESHOLD`, default 0.5). Fixtures use 0.8 s of
prepended silence for calibration and 3.0 s of trailing silence. Latency is measured from the end of the
last loud speech frame to the capture-ending decision; inference is the full CPU `classify()` call.
Fallback and latency columns in the table are over the 50 complete items (the incomplete item duplicates
per set are excluded there; the per-set premature columns use 40 standalone / 38 spliced).

## Results

| Classifier | Threshold | Standalone premature | Spliced premature | Complete latency median / p90 | Complete fallback | Inference median / p90 |
|---|---:|---:|---:|---:|---:|---:|
| TurnSense 1.1 int8 | 0.60 | 15.0% (6/40) | 2.6% (1/38) | 0.380 s / 2.500 s | 30.0% (15/50) | 21.4 ms / 51.5 ms |
| Smart Turn v3.2 int8 | 0.50 | 57.5% (23/40) | 36.8% (14/38) | 0.380 s / 0.380 s | 2.0% (1/50) | 9.2 ms / 9.5 ms |
| Smart Turn v3.2 fp32 | 0.50 | 57.5% (23/40) | 23.7% (9/38) | 0.380 s / 0.380 s | 6.0% (3/50) | 9.1 ms / 9.7 ms |
| Smart Turn v3.2 int8 | 0.70 | 50.0% (20/40) | 28.9% (11/38) | 0.380 s / 0.380 s | 6.0% (3/50) | 9.5 ms / 10.2 ms |
| Smart Turn v3.2 fp32 | 0.70 | 52.5% (21/40) | 15.8% (6/38) | 0.380 s / 0.380 s | 6.0% (3/50) | 9.3 ms / 9.8 ms |
| Smart Turn v3.2 int8 | 0.90 | 32.5% (13/40) | 15.8% (6/38) | 0.380 s / 2.500 s | 14.0% (7/50) | 9.4 ms / 9.8 ms |
| Smart Turn v3.2 fp32 | 0.90 | 40.0% (16/40) | 10.5% (4/38) | 0.380 s / 2.464 s | 16.0% (8/50) | 9.3 ms / 10.0 ms |

Combined fallback over all evaluated items (including both incomplete sets) was 35.9% (46/128) for
TurnSense, 3.9–15.6% for Smart Turn int8, and 5.5–15.6% for Smart Turn fp32 across the sweep.

## Per-item failures at default thresholds

### TurnSense (threshold 0.60)

- Standalone premature (6): `eot-inc-07`, `eot-inc-17`, `eot-inc-27`, `eot-inc-34`, `eot-inc-36`, `eot-inc-37`.
- Spliced premature (1): `eot-inc-37`.
- Complete fallback (15): `eot-com-05`, `eot-com-08`, `eot-com-10`, `eot-com-15`, `eot-com-16`,
  `eot-com-19`, `eot-com-28`, `eot-com-30`, `eot-com-32`, `eot-com-33`, `eot-com-36`, `eot-com-40`,
  `user-chat-bye2`, `user-chat-hi`, `user-chat-laugh`.

### Smart Turn v3.2 int8 (threshold 0.50)

- Standalone premature (23): `eot-inc-01`, `eot-inc-05`, `eot-inc-07`, `eot-inc-09`, `eot-inc-12`,
  `eot-inc-14`, `eot-inc-15`, `eot-inc-16`, `eot-inc-17`, `eot-inc-23`, `eot-inc-24`, `eot-inc-25`,
  `eot-inc-27`, `eot-inc-29`, `eot-inc-30`, `eot-inc-31`, `eot-inc-33`, `eot-inc-34`, `eot-inc-35`,
  `eot-inc-36`, `eot-inc-37`, `eot-inc-38`, `eot-inc-40`.
- Spliced premature (14): `eot-inc-03`, `eot-inc-05`, `eot-inc-08`, `eot-inc-09`, `eot-inc-10`,
  `eot-inc-14`, `eot-inc-16`, `eot-inc-22`, `eot-inc-26`, `eot-inc-30`, `eot-inc-31`, `eot-inc-33`,
  `eot-inc-34`, `eot-inc-38`.
- Complete fallback (1): `eot-com-10`.

### Smart Turn v3.2 fp32 (threshold 0.50)

- Standalone premature (23): `eot-inc-01`, `eot-inc-03`, `eot-inc-05`, `eot-inc-07`, `eot-inc-09`,
  `eot-inc-12`, `eot-inc-14`, `eot-inc-15`, `eot-inc-16`, `eot-inc-17`, `eot-inc-20`, `eot-inc-23`,
  `eot-inc-24`, `eot-inc-25`, `eot-inc-29`, `eot-inc-30`, `eot-inc-31`, `eot-inc-33`, `eot-inc-34`,
  `eot-inc-35`, `eot-inc-36`, `eot-inc-38`, `eot-inc-40`.
- Spliced premature (9): `eot-inc-05`, `eot-inc-14`, `eot-inc-16`, `eot-inc-26`, `eot-inc-30`,
  `eot-inc-31`, `eot-inc-32`, `eot-inc-33`, `eot-inc-34`.
- Complete fallback (3): `eot-com-10`, `user-chat-hi`, `user-chat-thanks`.

At 0.70/0.90 the complete fallback sets were: int8 0.70 `eot-com-10`, `eot-com-19`, `eot-com-31`;
fp32 0.70 `eot-com-10`, `user-chat-hi`, `user-chat-thanks`; int8 0.90 `eot-com-10`, `eot-com-19`,
`eot-com-31`, `eot-com-39`, `eot-com-40`, `user-chat-hi`, `user-chat-thanks`; fp32 0.90 `eot-com-10`,
`eot-com-19`, `eot-com-28`, `eot-com-31`, `eot-com-34`, `user-chat-hi`, `user-chat-nice`,
`user-chat-thanks`.

## Recommendation

Do not adopt Smart Turn v3.2 as the default. Restoring mid-sentence prosody with splicing materially
reduces Smart Turn's premature cut-offs (int8 57.5% → 36.8%; fp32 57.5% → 23.7% at threshold 0.5), and
fp32 is stronger than int8. But even on the spliced set it still cuts off far more unfinished speech
than TurnSense (fp32 23.7% vs 2.6% at default thresholds), and raising the threshold to 0.90 only
brings fp32 spliced to 10.5% while leaving 40% of standalone fragments and 16% of complete items
falling back. Keep `turnsense` as the default and keep Smart Turn selectable via
`LFM_TURN=smartturn` / `--turn smartturn`. If Smart Turn is revisited, prefer fp32 at a higher threshold
and collect human-recorded mid-sentence pauses as the next evidence set.
