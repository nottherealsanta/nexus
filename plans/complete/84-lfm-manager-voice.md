# 84 — LFM3 Audio as the Manager's local voice; General (diamond) rail entry

State: in progress (started 2026-12-16). Steps 1–5 merged; step 6 (live acceptance) is open and is done together
with [86](86-manager-voice-choice.md) step 7 (live session with the user), after the T/A2 evaluation.

The Manager gets a third voice mode, `lfm`, which is the new default: **LiquidAI LFM3 Audio 2B (MLX 4-bit)** hears the
user, chats locally, and hands everything else to the Manager model (`[manager] model`, default `copilot/gpt-6-luna`)
through one `ask_manager` tool, the same way GPT-Live ("Codex voice") delegates. The design is ported from the
benchmarked reference in `../duplex-eval/lfm3-voice` (server `live_voice.py`, client `terminal_voice.py`, `earcons.py`,
TurnSense, Trelis barge-in); it is not redesigned.

## Decisions (user, 2026-12-16)

1. **Modes:** `manager.mode = lfm | live | pipeline`, default `lfm`. Settings toggle between them.
2. **Audio client in Rust**, in both TUI and Rune: Apple VoiceProcessingIO (AEC) engine, energy VAD + TurnSense
   end-of-turn, Trelis barge frames, earcons, metrics. Shared code lives in a new shared crate `nexus-voice`
   (own repository, submodule, Cargo git rev in both clients). The LFM server stays Python (separate uv env, Python
   3.12, MLX), supervised by Core; clients reach it only through Core.
3. **Tools:** in Manager mode LFM gets one `ask_manager` tool, guarded by the current clip's ASR transcript; Core
   sends that transcript (not model text) to the Manager and LFM speaks the answer via a TTS pass. The demo
   lights/weather tools stay in a standalone demo mode used for the acceptance checks.
4. **Manager episodes become visible sessions** under **General** (not a project; first a pinned diamond rail entry, since moved to
   **View all sessions** in the Manager dropdown). This replaces the former "Manager has no timeline" exception. The Manager gains weather and web
   search tools.
5. **Wake word always starts the Manager** voice call (enabling the Manager if needed).
6. **Keep warm:** settings to keep the LFM server (models resident) and the GPT-Live connection warm.
7. **Names:** Concierge is the voice model (LFM or Codex voice), and Manager is the session it hands deeper work to. The UI tiers read "Concierge" and "Concierge + Manager".
8. **Actions:** the Concierge has no action tools. The Manager opens projects, sessions and websites and starts recording; website and recording actions are client events.
9. **Typeable Manager sessions:** typed messages go to the Manager like handed-over speech. Default model `copilot/gpt-6-luna`, medium effort.
10. **Session selection:** handoffs continue the latest Manager session unless it is archived; typed input targets the chosen session. Use compaction, not time or size rollover.
11. **The Concierge gives the Manager a voice:** one assistant to the user; it chats, answers "What's up?" from the
    status digest, and hands everything else to the Manager with `ask_manager`. Codex voice keeps plain delegation.
12. **Manager composer:** "Manager" in purple with the session's model and effort; `!` is plain text; no steer/queue.
13. **Project brief:** the Manager reads only a registered project's root `AGENTS.md`, clipped and fenced as data, before handing off new work.

## Acceptance utterances (beyond the brief's §9)

All of these are Concierge + Manager (the Concierge hands over; the Manager acts). Chit-chat stays Concierge only;
"What's up?" is answered locally from Core's status digest (`status_update`, spoken verbatim).

| Utterance | Expected Manager action |
| --- | --- |
| "Open the <name> project" | `open_project` / `navigate`, screen moves |
| "Open a session about …" | `open_session`: best match opened |
| "Start recording" | `start_recording`: voice call ends, recorder starts |
| "What is the weather in Bangalore?" | `weather` |
| "When is the next event from Apple?" | `web_search` |
| "Open Hugging Face" | `open_website` → https://huggingface.co in the default browser |
| "How's your day going?" | none (Concierge chats) |

## Steps

- [x] 1. LFM server in Prime `lfm-voice/` (port of `live_voice.py`, demo + manager tool modes, delegate protocol,
      checks).
- [x] 2. `nexus-voice` Rust crate: VPIO engine, turn logic, earcons, protocol client, metrics, CLI for acceptance.
- [x] 3. Core: `lfm` mode, server supervisor, WebSocket/turn-check proxy, delegation, warm settings, `nexus voice lfm`. GPT-Live warm uses a local WebRTC offer only; no unowned provider call. Real LFM audio acceptance remains in step 6.
- [x] 4. Core: visible Manager episodes for the General rail entry; weather and web search Manager tools.
- [x] 5. TUI + Rune: `lfm` mode via `nexus-voice`, diamond General rail entry, wake starts the Manager, purple
      Manager composer (typed input), `open_url` / `start_recording` events. Settings render from the manifest.
      Audio paths not yet run live.
- [ ] 6. Live acceptance (§9 of the brief): end to end, chat, interruption counts, AEC check, end of turn, resources.
      Folded into [86](86-manager-voice-choice.md) step 7. 2026-12-18: the user recorded 10 chat prompts
      (`lfm-voice/evals/user_wavs/`); the evaluation reruns with those plus Libra-TTS for every other input.

## Text pipeline default (user decisions 2026-12-16; landed 2026-12-17)

Follow-up (defects found live, interruptions with resume, the text-vs-LFM3-Audio decision): [86](86-manager-voice-choice.md).

The Manager's local voice server runs a text pipeline by default (`LFM_MODEL=text`); the LFM3-Audio path stays
available as `LFM_MODEL=audio`, and `omni` keeps working.

- **Models and voice:** Cohere Transcribe 2 Nano (already loaded) transcribes each clip; `LiquidAI/LFM3-1.7B-MLX-4bit`
  (via mlx-vlm) routes and chats; Phonon `hf://gradium/phonon-40m-en` (q8) speaks with the Sterling voice
  (`6MFfc37kq0sBjBjy`) from the `gradium/phonon-voices` catalogue. The model id and voice constants live in one place,
  `lfm-voice/lfm_voice/models.py`. Phonon is CC BY-NC 4.0 (non-commercial), accepted by the user 2026-12-16.
  Both `lfm-voice` and Core's `[speech] tts_model` use Phonon 40m-en (user decision 2026-12-18).
- **Routing:** one pass (experiment variant C) with a deterministic safety net. If the model answers locally but the
  transcript satisfies `is_request_for_core`, `is_status_request` (with a digest) or `is_pending_reply` (pending > 0),
  it takes the route the existing guards would (ask_manager / status_update). All existing guards stay on model tool
  calls. If the 42-item harness shows any missed request (tool -> local), the default switches to two passes (B).
- **Speech:** no preamble before a tool call: the first sentence is buffered until the output is clearly not a tool
  call, then streamed to Phonon; `<think>`/`</think>` and tool-call markup are stripped from anything spoken. Chat
  answers are 1-2 short spoken sentences, no emoji/markdown/lists, and the status digest is not recited unless asked
  about status/sessions. Delegate answers, status digests and demo tool results are spoken through Phonon too. The
  wire protocol is unchanged; barge-in/cancellation stops LLM generation and Phonon.
- **History and downloads:** text mode keeps conversation history as text (transcripts + answers), bounded like
  before. `python -m lfm_voice download` fetches the configured Phonon model files and the single configured voice
  file (`hf_hub_download`, not the whole voice catalogue). The experiment harness also carries variant A2
  (LFM3-Audio two passes with Cohere transcribing concurrently on the same MLX device) for comparison; A2 is not a
  server mode.

## ASR runtime (2026-12-16)

Cohere Transcribe 2 Nano replaces the second LFM3 "Perform ASR in English." pass for tool-turn and short-pending
transcripts. Model `mlx-community/cohere-transcribe-2.0-nano-8bit` at revision
`a672c2ff33b580749bd81473b4526a1a0b021e9f`; runtime `mlx-audio` from Git pinned to
`1e3eb780dc1f35913170c174988257a244d13246`. Cohere loads with LFM3 at server startup (offline from the HF cache) and
runs on the existing single-worker voice executor; LFM3 keeps routing, chat and TTS. `python -m lfm_voice download`
fetches the snapshot; `heard`/`delegate` protocol and tool-turn-only gating are unchanged. Local check on
"Ask the manager to run the tests in nexus core.": Cohere 0.049 s vs LFM3 0.146 s (warm), same transcript; manager-mode
`check_concierge.py` 8/8 PASS (same as `main`); server RSS with both models loaded ~3.15 GiB.

## Known issues carried over (do not fix by switching models)

1. 2B chat quality: occasional invented facts (e.g. copying an earlier tool answer).
2. Slow replies when TurnSense is unsure (2.5 s fallback on 9/15 live turns); tune `AUTO_FALLBACK_FRAMES` with
   recorded WAVs (1.2–1.5 s), not yet validated.
3. No user transcript is sent to the client (server computes ASR on tool turns only).
4. A local energy-VAD interrupt is silent; only a server `barge` plays the interrupted earcon.
5. Mic gated ~0.19 s per thinking tick.
6. GPU and memory metrics are device-wide; MLX peak memory is not logged.
7. Live evidence is one speaker on one machine.
