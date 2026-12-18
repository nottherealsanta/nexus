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

## Combined rules (in-process, Smart Turn fp32)

For combo models `turn_eval.py` re-checks at the extra trailing-silence milestones (800 ms or 1200 ms,
using the same `Check` id/audio-window path as the 380 ms check) and measures trailing silence from the
last voiced frame. `combo-and` uses only the existing 380 ms check.

| Model | Standalone premature | Spliced premature | Complete latency median / p90 / mean | Complete fallback | Inference median / p90 |
|---|---:|---:|---:|---:|---:|
| TurnSense 1.1 int8 (0.60) | 15.0% (6/40) | 2.6% (1/38) | 0.380 / 2.500 / 0.829 s | 30.0% (15/50) | 21.8 / 52.1 ms |
| Smart Turn fp32 (0.50) | 57.5% (23/40) | 23.7% (9/38) | 0.380 / 0.380 / 0.286 s | 6.0% (3/50) | 8.9 / 9.0 ms |
| `combo-or-late:0.7` (800 ms) | 42.5% (17/40) | 15.8% (6/38) | 0.380 / 0.800 / 0.387 s | 4.0% (2/50) | 25.6 / 53.9 ms |
| `combo-or-late:0.9` (800 ms) | 35.0% (14/40) | 10.5% (4/38) | 0.380 / 0.800 / 0.455 s | 8.0% (4/50) | 25.5 / 54.5 ms |
| `combo-or-late-1200:0.7` | 27.5% (11/40) | 5.3% (2/38) | 0.380 / 1.200 / 0.491 s | 4.0% (2/50) | 25.3 / 54.2 ms |
| `combo-or-late-1200:0.9` | 22.5% (9/40) | 2.6% (1/38) | 0.380 / 1.200 / 0.543 s | 8.0% (4/50) | 25.7 / 55.3 ms |
| `combo-and` (Smart ≥ 0.5) | 10.0% (4/40) | 0.0% (0/38) | 0.380 / 2.500 / 0.872 s | 32.0% (16/50) | 28.0 / 56.3 ms |

The best qualifying rule is `combo-or-late-1200` with Smart fp32 threshold 0.9 (it matches TurnSense's
spliced premature 2.6%, cuts complete fallbacks from 30% to 8%, and cuts mean complete latency from
0.829 s to 0.543 s). Its spliced premature item is `eot-inc-37`; complete fallbacks are `eot-com-10`,
`eot-com-19`, `eot-com-28`, `user-chat-hi`. The 0.7 variant has spliced premature 5.3% (>5%) and is
excluded by the criterion. `combo-and` eliminates spliced premature cut-offs but falls back more than
TurnSense (32%), so it does not beat TurnSense on fallback.

## Recommendation

Do not adopt Smart Turn alone as the default. TurnSense stays the default for accuracy; Smart Turn
alone still cuts off 23.7% of spliced incomplete fixtures. `combo-or-late-1200` (Smart fp32 ≥ 0.9
after 1200 ms of trailing silence, otherwise TurnSense ≥ 0.60) beats TurnSense on fallback and mean
latency while matching its 2.6% spliced premature cut-off; it is added as `LFM_TURN=combo` /
`--turn combo` with `LFM_COMBO_RULE` (default `or-late`), `LFM_COMBO_LATE_MS` (default `1200`),
`LFM_COMBO_SMART_THRESHOLD` (default `0.9`), and `LFM_COMBO_TURN_THRESHOLD` (default `0.60`).

Implementation caveat: the current Rust client issues `/turn-check` once at 380 ms and its request
audio ends with about 160 ms of trailing silence, so the server-side combo's late branch cannot fire
until the client re-checks at 1200 ms (or sends the trailing-silence duration/audio with a longer
tail). The evaluation models the extra 1200 ms check; live adoption of combo requires that client
follow-up.
