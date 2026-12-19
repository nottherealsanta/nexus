# 91. Cascade Manager voice: Core-side STT/TTS with Loyal on hamming

Goal (user, 2026-12-19): a local Manager voice that comes as close to GPT-Live as possible: fast replies, good
understanding of casual speech, good tool sense (hand work to the Manager, stay conversational while it runs,
weave results in). Hardware is fixed for now: `hamming` (M4 Mac mini, 16 GB, tailscale `100.96.162.55`).
Follows [88](88-duplex-voice-front.md); the LFM3 engine in `nexus-full-duplex` (branch `lfm3-engine`) stays as
the reference and fallback.

## Architecture (user decision 2026-12-19)

- hamming runs only the assistant LLM: Loyal 6GB (`LoyalAI/loyal-6gb`, 27B ternary TQ1_0, 6.16 GB GGUF) on
  llama-server, OpenAI-compatible, launchd `local.loyal-llm` on `100.96.162.55:8081` (model id `loyal`). The URL
  is configurable so the model can be swapped.
- Nexus Core does everything else, so phone clients get it too: VAD (Silero) + Smart Turn v3.2, the
  backchannel detector, Cohere STT (`mlx-community/cohere-transcribe-2.0-nano-8bit`) and Phonon TTS
  (`gradium/phonon-40m-en`), streamed per clause.
- The Manager is unchanged. The voice model has one tool, `delegate(text)`; results come back asynchronously.
- TUI is half duplex (mic muted while the model speaks, a key barges in); full duplex is Rune only.

## Status

- [x] 1. Loyal served on hamming (2026-12-19). The official patched llama.cpp falls back to CPU for TQ1_0
      (4.3 tok/s); Beomi's Metal fork (`loyal-6gb-metal` `5bcba37`) gives 15.5 tok/s decode, ~68 tok/s prefill
      on 1.5k tokens, warm TTFT 0.48 s with a fully cached prompt, cold 19 s. Flags: `--ctx-size 16384
      --ubatch-size 256 -ctk q8_0 -ctv q8_0 -t 8 --flash-attn on --jinja --reasoning-format deepseek
      --parallel 1`, card sampling. Table: `hamming:~/repos/voice-cascade-bench/results/loyal_tuning.md`.
- [x] 2. Behavioural replay of the GPT-Live call `20261219-123127-live` (`~/repos/voice-cascade-bench-mac`
      `47f5bf3`, `results/replay.md`, WAVs in `results/wavs/`). Delegated on the same 6 turns as GPT-Live in 4/4
      runs, recheck on challenge 4/4, no mechanism talk; clarifying question only 1/4; sometimes says "still
      loading" on late result turns. Latency is the gap: TTFT median ~1.7–2.6 s on user turns, ~3 s on result
      turns (GPT-Live ~0.3 s), because small prefills of 20–60 tokens take 0.5–3 s on this M4.
      User said go (2026-12-19).
- [ ] 3. Core `cascade` mode, in parts:
      (a) `nexus/manager/live/turn.py`: Silero VAD + Smart Turn v3.2 on ONNX Runtime (branch `cascade-turn`);
      (b) `nexus/manager/live/cascade_brain.py`: Loyal conversation, `delegate`, async results, announcement
      policy, guard, dedupe, history hygiene, incremental prefill (branch `cascade-brain`);
      (c) latency: best prefill request shape and server flags (in progress on hamming);
      (d) [x] (branch `cascade-voice`) `nexus/manager/live/cascade.py` adapter: audio socket, resampling, STT, Phonon per clause, cached acks,
      barge-in, recording; `manager.mode = "cascade"` with a configurable LLM URL;
      (e) TUI + Rune mode option (parity), TUI half duplex with a barge key; porting-ledger row;
      (f) the backchannel detector (`pipecat-ai/backchannel-detector`) for barge-in vs "mm-hm".
- [ ] 4. Live check by the user against GPT-Live with recorded calls.

## Latency mitigations (planned)

Prefill the user's words while they speak (interim STT → KV cache), prefill each Manager result on arrival, warm
the system prompt at call start, play a cached ack clip on delegation turns. Target after that: ~0.8–1.3 s to
first audio.
