# LFM voice server

Python 3.12 on Apple Silicon. Run `uv sync`, then `uv run python -m lfm_voice download` online to populate the four model caches. The Trelis repository is gated: accept its conditions and log in with `hf auth login`. Alternatively set `LFM_TRELIS_DIR` to a directory containing `barge-in-detector.pt`. The server defaults to Hugging Face offline mode; no token is embedded.

Run `uv run python -m lfm_voice serve --tools demo --port 7861` or use `--tools manager` for the Concierge, the Manager's voice. Manager mode retains the single `ask_manager` tool for actions, Nexus requests and live data; social chat stays local. `--barge trelis|off` controls interruption detection. `LFM_PORT`, `LFM_BARGE`, `LFM_TTS=native`, and `LFM_MODEL=audio` are supported. With a Core `menu` message the Concierge routes by picking one numbered menu line and reports it in `delegate.choice`; `uv run python checks/menu_probe.py` probes that offline. See [PROTOCOL.md](PROTOCOL.md). `LFM_TEST_WAVS` points the reference checks at the reference WAV directory. Run `uv run python checks/check_concierge.py --port 7861` against a manager-mode server to check the recorded routing examples without playing audio.

Assets: LiquidAI/LFM3-Audio-2B-MLX-4bit, brgroup/TurnSense (revision 341dd68c9df87d74d35b9cee63a1dcf0fff24966), Trelis/barge-in-detector, UsefulSensors/moonshine-tiny (revision 390624ed33d594443aa4aa221f5b9f283b545b5a). Model licences are in their respective repositories; vendored Trelis source and notices are in `trelis-notices/` (Apache-2.0). Weights are not vendored.

## Known issues carried over

1. 2B chat quality: occasional invented facts, such as copying an earlier tool answer.
2. Slow replies when TurnSense is unsure; fallback tuning against WAVs is not validated.
3. No user transcript is sent to the client except manager delegation; ASR runs on tool turns only.
4. A local energy-VAD interrupt is silent; only a server barge plays the interrupted earcon.
5. Mic gated about 0.19 seconds per thinking tick.
6. GPU and memory metrics are device-wide; MLX peak memory is not logged.
7. Live evidence is one speaker on one machine.
