# LFM voice server

Python 3.12 on Apple Silicon. Run `uv sync`, then `uv run python -m lfm_voice download` online to populate the model caches. The Trelis repository is gated: accept its conditions and log in with `hf auth login`. Alternatively set `LFM_TRELIS_DIR` to a directory containing `barge-in-detector.pt`. The server defaults to Hugging Face offline mode; no token is embedded.

Run `uv run python -m lfm_voice serve --tools demo --port 7861` or use `--tools manager` for the Concierge, the Manager's voice. The default manager pipeline is text: Cohere Transcribe 2 Nano hears the clip, `LiquidAI/LFM3-1.7B-MLX-4bit` routes and chats in one pass, and Phonon `hf://gradium/phonon-13.3m-en` (q8) speaks with the Sterling voice from `gradium/phonon-voices`. Manager mode retains the single `ask_manager` tool for actions, Nexus requests and live data; social chat stays local. `--barge trelis|bcdet|off` controls interruption detection (default `trelis`). `bcdet` is Pipecat's `pipecat-ai/backchannel-detector` (BSD-2-Clause, revision `4896f4774cdf1a9c5b581b0cd4a0c4000e8bb854`, `backchannel-fp32.onnx`): barge when p(floor) ≥ `LFM_BARGE_THRESHOLD` (default 0.7), derived from `bot_state` on the server's output timeline; `LFM_BARGE_GATE=on|off` / `--barge-gate` toggles the 250 ms Silero gate (on by default; Trelis keeps 0.68). `--turn turnsense|smartturn|combo` (or `LFM_TURN`, default `combo`) selects the `/turn-check` end-of-turn classifier; `smartturn` loads `pipecat-ai/smart-turn-v3` v3.2 (`LFM_SMARTTURN_VARIANT=int8|fp32`, default `int8`; `LFM_SMARTTURN_THRESHOLD`, default `0.5`); `combo` pairs TurnSense with Smart Turn fp32 (`LFM_COMBO_RULE=or-late|and`, default `or-late`; `LFM_COMBO_LATE_MS`, default `1200`; `LFM_COMBO_SMART_THRESHOLD`, default `0.9`; `LFM_COMBO_TURN_THRESHOLD`, default `0.60`). If the Smart Turn model is missing at startup, `combo` logs a warning and falls back to TurnSense. `LFM_PORT`, `LFM_BARGE`, `LFM_TTS=native`, and `LFM_MODEL=text|audio2|audio|omni` (default `text`) are supported; `audio2` is LFM3-Audio 2B with Cohere transcript guards and interleaved native speech, and `audio` keeps the previous LFM3-Audio path. See [PROTOCOL.md](PROTOCOL.md). `LFM_TEST_WAVS` points the reference checks at the reference WAV directory. Run `uv run python checks/check_concierge.py --port 7861` against a manager-mode server to check the recorded routing examples without playing audio.

Assets: LiquidAI/LFM3-1.7B-MLX-4bit (text default), LiquidAI/LFM3-Audio-2B-MLX-4bit (audio/omni), mlx-community/cohere-transcribe-2.0-nano-8bit (revision a672c2ff33b580749bd81473b4526a1a0b021e9f; ASR via `mlx-audio` pinned to Git `1e3eb780dc1f35913170c174988257a244d13246`), Phonon `hf://gradium/phonon-13.3m-en` (q8; CC BY-NC 4.0) and the Sterling voice file `voices/6MFfc37kq0sBjBjy.safetensors` from `gradium/phonon-voices` (revision 48cc4f312168a83651a71485b58640f09ad4bc36), brgroup/TurnSense (revision 341dd68c9df87d74d35b9cee63a1dcf0fff24966), pipecat-ai/smart-turn-v3 (revision f766f81d3cfdf7737ac64aad813d91bbfd56bf93; BSD-2-Clause), Trelis/barge-in-detector, pipecat-ai/backchannel-detector (revision 4896f4774cdf1a9c5b581b0cd4a0c4000e8bb854, BSD-2-Clause), UsefulSensors/moonshine-tiny (revision 390624ed33d594443aa4aa221f5b9f283b545b5a). Model licences are in their respective repositories; vendored Trelis source and notices are in `trelis-notices/` (Apache-2.0). Weights are not vendored. `python -m lfm_voice download` fetches the configured Phonon model files and the single configured voice file, not the whole voice catalogue.

## Trying the Manager voice live

1. Run `uv run python -m lfm_voice download` once (or `nexus voice lfm init`).
2. Restart Core (`nexus restart`) so the supervisor starts the current `lfm-voice` with the new default; confirm
   `nexus voice lfm status` reports `"state": "ready"` (`rate` 24000, `trelis` true). Keep `manager.mode = "lfm"`
   (the default) and `manager.enabled = true` / `manager.lfm_warm` as you prefer.
3. Start a Manager voice call from TUI/Rune or `nexus manager`; the default text pipeline answers and delegates.
4. To switch back to LFM3-Audio, restart Core with `LFM_MODEL=audio` in its environment (the supervisor passes its
   environment to `uv run ... serve`); `LFM_MODEL=omni` selects the Omni model. `nexus voice lfm status` confirms the
   loaded model id in the supervisor log/readiness (same `ready` handshake and 24 kHz rate).

## Known issues carried over

1. 2B chat quality: occasional invented facts, such as copying an earlier tool answer.
2. Slow replies when TurnSense is unsure; fallback tuning against WAVs is not validated.
3. No user transcript is sent to the client except manager delegation; ASR runs on tool turns only.
4. A local energy-VAD interrupt is silent; only a server barge plays the interrupted earcon.
5. Mic gated about 0.19 seconds per thinking tick.
6. GPU and memory metrics are device-wide; MLX peak memory is not logged.
7. Live evidence is one speaker on one machine.

## Evaluation harness (plan 86)

`lfm-voice/evals/` is the automatic evaluation for the Manager voice. From `lfm-voice/`:

```
uv run python -m evals.run --mode text --suite chat --suite status
uv run python -m evals.run --mode audio --suite all
```

`--mode` accepts `text`, `audio2` and `audio`.
Suites 1–14 live as JSON data under `evals/suites/` (use `--suite all`, repeatable names, or `--limit N`
for a smoke run). Suite 12 (`interruptions`: I1–I10 at early/middle/near-end cuts, plus the lighthouse side-question
case) is driven with a real Trelis barge (`--barge trelis`); `--judge claude-cli` scores resume continuity with the
existing Claude Code sign-in (no new secrets). The runner starts its own server on a free port unless
`--address host:port` is given, drives the real `/voice` WebSocket protocol like `nexus-voice` (real-time playback
clock, barge frames `(turn | 1<<31)`, `playback_stopped` with optional `played_ms`, `heard` after playback),
synthesizes inputs with cached Phonon `ptts` voices (plus the approved extra catalogue voices when present),
re-transcribes returned audio with Cohere, writes results to gitignored `evals/out/`, and renders
`reports/manager-voice-eval-<date>.md` at the repository root. Non-speech and 10 dB/0 dB SNR noise conditions are
synthetic. `--input user` uses `evals/user_wavs/<id>.wav` where present instead of Phonon synthesis (and reports
how many items used the user's voice); record them with `uv run python -m evals.record` (see
[`evals/README.md`](evals/README.md)). `evals/legacy/` holds the ported `/tmp/voice-e2e/` scripts and results;
`evals/out/inputs/`, `evals/out/results-*`, and `evals/user_wavs/` are never committed.

### End-of-turn evaluation

`evals/suites/17-end-of-turn.json` holds 40 incomplete mid-sentence pauses with continuations and 40 complete
utterances. `evals/libra_synth.py` synthesizes their Libra clips into `evals/out/libra/`. `evals/turn_eval.py`
replays suite 17 through the Python port of the Rust client turn detector and compares classifiers in-process
(same `classify()` and thresholds as `/turn-check`). `--incomplete-set {standalone,spliced,both}` selects the
incomplete fixtures (default `both`): `standalone` synthesizes the `pre` fragment on its own, while `spliced`
synthesizes `pre + continuation` as one utterance and cuts it using word timestamps from
`openai/whisper-base.en` (revision 911407f4214e0e1d82085af863093ec0b66f9cd6), caching the spliced WAVs under
`evals/out/spliced/`.

```
uv run python evals/turn_eval.py --models turnsense,smartturn-int8,smartturn-fp32 --incomplete-set both
```
