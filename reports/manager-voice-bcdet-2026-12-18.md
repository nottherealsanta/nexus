# Manager voice — Pipecat backchannel detector (`--barge bcdet`) on suite 12 (2026-12-18)

`lfm-voice/` on branch `lfm-bcdet`. Text mode (T), `--input user --synth libra --judge claude-cli`,
suite 12 (`12-interruptions`), one run at a time on the GPU. Four configurations:

| Run | Command flags | Gate |
|---|---|---|
| `off` | `--barge off` | n/a |
| `trelis` | `--barge trelis` | Silero 250 ms (default, threshold 0.68) |
| `bcdet` gate on | `--barge bcdet` | Silero 250 ms (default, threshold 0.7) |
| `bcdet` gate off | `LFM_BARGE_GATE=off --barge bcdet` | none (threshold 0.7) |

Commands (from `lfm-voice/`, one per run; results copied to gitignored `evals/out/bcdet-*.json`):

```
uv run python -m evals.run --mode text --suite interruptions --input user --synth libra \
  --judge claude-cli --barge off --label bcdet-off --date 2026-12-18
uv run python -m evals.run --mode text --suite interruptions --input user --synth libra \
  --judge claude-cli --barge trelis --label bcdet-trelis --date 2026-12-18
uv run python -m evals.run --mode text --suite interruptions --input user --synth libra \
  --judge claude-cli --barge bcdet --label bcdet-gate-on --date 2026-12-18
LFM_BARGE_GATE=off uv run python -m evals.run --mode text --suite interruptions --input user \
  --synth libra --judge claude-cli --barge bcdet --label bcdet-gate-off --date 2026-12-18
```

## Model

- `pipecat-ai/backchannel-detector`, revision `4896f4774cdf1a9c5b581b0cd4a0c4000e8bb854`
  (fetched with `huggingface_hub.hf_hub_download`, pinned in `lfm_voice/bcdet.py`), file
  `backchannel-fp32.onnx` (sha256 `3e5d47740e5f75211cc78c5df701be9afe7b76c4115144212a18598766909240`),
  `model.json`. Stored in the HF cache, not vendored.
- Licence: **BSD-2-Clause** (model card metadata and README). The linked code repository
  `https://github.com/pipecat-ai/pipecat-vap` returned HTTP 404 when checked on 2026-12-18, so its
  repo licence could not be read; only the model card licence is recorded.
- Adapter `lfm_voice/bcdet.py`: buffers two 20 ms barge frames into one 40 ms `[1, 640]` chunk, keeps
  the 7 recurrent state tensors per playback turn (reset on `playback_started`, like Trelis), builds
  `bot_state [1, 2, 8]` per 20 ms frame from the server output timeline (`first_audio_at`, sent audio
  duration, silence runs of ≥200 ms for bot pause; filler=0), and uses p(floor) = negative + floor_take.
  The client only sends barge frames after its 600 ms grace.
- Server knobs: `LFM_BARGE_THRESHOLD` (bcdet default 0.7; trelis stays 0.68) and `LFM_BARGE_GATE=on|off`
  / `--barge-gate on|off`. Default `--barge` remains `trelis`.

## Suite 12 results

Item-level passes (all rows of an item must pass). `I2 continuity` is the judge gate
`continues ≥ 4 and no_restart ≥ 4` (means listed). Latency is time from the first barge packet of the
interrupting utterance arriving at the server to the server sending its `barge` decision (includes the
250 ms voiced gate where enabled); `old audio` is the measured old-turn audio after the decision across
all cuts in the run.

| Metric | off | trelis | bcdet (gate on) | bcdet (gate off) |
|---|---:|---:|---:|---:|
| I1 correct | 0/5 | 5/5 | 4/5 (i1-5 missed) | 4/5 (i1-5 missed) |
| I2 correct | 0/5 | 5/5 | 5/5 | 5/5 |
| I3 correct | 0/5 | 5/5 | 5/5 | 5/5 |
| I4 correct | 0/5 | 5/5 | 5/5 | 5/5 |
| I5 correct | 5/5 | 3/5 | 4/5 | 4/5 |
| I6 correct | 4/5 | 4/5 | 4/5 | 4/5 |
| I7 correct | 5/5 | 5/5 | 5/5 | 5/5 |
| I8 correct | 0/5 | 5/5 | 4/5 (i8-3 missed) | 4/5 (i8-3 missed) |
| I2 continuity (continues/no_restart/natural means) | n/a (no cuts) | 5/5 (5.0/5.0/4.2) | 5/5 (5.0/5.0/3.6) | 5/5 (5.0/5.0/3.8) |
| Backchannel/noise false-stop | 0/10 (0%) | 2/10 (20%) | 1/10 (10%) | 1/10 (10%) |
| Barge decision latency median / p90 (n) | n/a (n=0) | 365.7 / 590.2 ms (44) | 370.8 / 832.5 ms (41) | 239.7 / 812.8 ms (41) |
| Old-audio stop max after decision (cuts) | n/a (no cuts) | 0.0 ms (44) | 0.0 ms (41) | 0.0 ms (41) |
| Old frames after decision (max) | n/a | 0 | 0 | 0 |
| Last-frame offset range (ms) | n/a | -7783.4…-868.4 | -7779.6…-801.8 | -7621.3…-765.9 |

`trelis` matches the 2026-12-18 Libra report exactly: I1–I4/I7/I8 5/5, I5 3/5 (i5-1, i5-4), I6 4/5
(i6-4), false-stop 2/10, I2 continuity means 5.0/5.0/4.2.

### Specific I5/I6 rows that failed

| Config | Failed rows |
|---|---|
| off | i6-4 keyboard `['not_verbatim_resume']` (no false stops) |
| trelis | i5-1 "Yeah." `['false_stop']`; i5-4 "Sure." `['false_stop']`; i6-4 `['not_verbatim_resume']` |
| bcdet gate on | i5-4 "Sure." `['false_stop']`; i6-4 `['not_verbatim_resume']` |
| bcdet gate off | i5-4 "Sure." `['false_stop']`; i6-4 `['not_verbatim_resume']` |

i6-4 fails the forced-cancel verbatim-resume check in every configuration including `off`; it is not a
barge-classifier false stop. Under `off` all I1–I4 and I8 rows fail `barge_not_triggered`; under both
bcdet variants i1-5 ("Stop it.") and i8-3 ("Stop." near end) also fail `barge_not_triggered`.

## Unit-ish check (Libra WAVs, synthetic bot_state)

Fed as 40 ms chunks with the bot timeline marked speaking; max class probabilities over the clip:

| WAV text | max p(floor) | max p(backchannel) | fired at threshold 0.7 |
|---|---:|---:|---|
| "Mm hmm." | 0.544 | 0.771 | no |
| "Right." | 0.396 | 0.919 | no |
| "Yeah." | 0.497 | 0.911 | no |
| "Sure." | 0.862 | 0.466 | yes (200 ms) |
| "Stop." | 0.814 | 0.417 | yes (240 ms) |
| "Stop it." | 0.707 | 0.598 | yes (440 ms) |
| "Wait, what's a cloud called?" | 0.883 | 0.588 | yes (320 ms) |
| "How old is rain?" | 0.885 | 0.506 | yes (480 ms) |

## Recommendation

**Do not adopt `--barge bcdet` at threshold 0.7** (with or without the Silero gate); keep `trelis` as
default. bcdet reduces backchannel/noise false stops from 2/10 to 1/10 ("Sure." still peaks at p(floor)
0.862), but loses real interruption cuts that Trelis catches: I1 4/5 (misses "Stop it.") and I8 4/5
(misses "Stop." near end), dropping below the ≥90% interruption gates. Turning the gate off only cuts
median decision latency (370.8 → 239.7 ms); p90 stays 812.8 ms, worse than Trelis's 590.2 ms, with the
same I5/I8 failures. A threshold sweep in 0.6–0.8 cannot separate these cases: 0.6 admits "Sure." even
more easily, while 0.8 would miss near-threshold stops. Old-audio stop behaviour (0 ms, 0 frames after
decision) is unaffected and okay in every configuration.
