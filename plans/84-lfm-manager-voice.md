# 84 — LFM3 Audio as the Manager's local voice; General (diamond) rail entry

State: in progress (started 2026-12-16).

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
4. **Manager episodes become visible sessions** under the pinned first rail entry, the diamond **General** (not a
   project). This replaces the former "Manager has no timeline" exception. The Manager gains weather and web
   search tools.
5. **Wake word always starts the Manager** voice call (enabling the Manager if needed).
6. **Keep warm:** settings to keep the LFM server (models resident) and the GPT-Live connection warm.
7. **Names:** Concierge is the voice model (LFM or Codex voice), and Manager is the session it hands deeper work to. The UI tiers read "Concierge" and "Concierge + Manager".
8. **Actions:** the Concierge has no action tools. The Manager opens projects, sessions and websites and starts recording; website and recording actions are client events.
9. **Typeable Manager sessions:** typed messages go to the Manager like handed-over speech. Default model `copilot/gpt-6-luna`, medium effort.
10. **Session selection:** handoffs continue the latest Manager session unless it is archived; typed input targets the chosen session. Use compaction, not time or size rollover.

7. **Names (user, 2026-12-16): Concierge + Manager.** The *Concierge* is the voice model (LFM or Codex voice): it
   chats and does quick actions itself. The *Manager* is the luna session it hands deeper work to. The UI tiers read
   "Concierge" and "Concierge + Manager".
8. **The Concierge gives the Manager a voice** (user, 2026-12-16, replacing an earlier "Concierge actions" idea): it is
   a good voice model that chats and works closely with the Manager, with one tool, `ask_manager` (guarded by the
   current clip's ASR transcript). Every action belongs to the Manager: `open_project`, `open_session`,
   `start_recording` (client ends the voice call, starts the recorder), `open_website` (system default browser, never
   shell `open`), `weather`, `web_search`. Codex voice keeps plain delegation.
10. **Manager session continuity:** every handoff continues the most recent Manager session; a new one starts only
    when the last one is archived (or none exists).
9. **Manager sessions are typeable:** the composer shows "Manager" in purple; typed messages go to the Manager like
   handed-over speech. The default Manager model is `copilot/gpt-6-luna` at medium effort.

## Acceptance utterances (beyond the brief's §9)

| Utterance | Expected |
| --- | --- |
All of these are Concierge + Manager (the Concierge hands over; the Manager acts). Chit-chat stays Concierge only.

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
- [ ] 5. TUI + Rune: `lfm` mode via `nexus-voice`, settings, diamond rail entry, wake starts the Manager.
- [ ] 6. Live acceptance (§9 of the brief): end to end, chat, interruption counts, AEC check, end of turn, resources.

## Known issues carried over (do not fix by switching models)

1. 2B chat quality: occasional invented facts (e.g. copying an earlier tool answer).
2. Slow replies when TurnSense is unsure (2.5 s fallback on 9/15 live turns); tune `AUTO_FALLBACK_FRAMES` with
   recorded WAVs (1.2–1.5 s), not yet validated.
3. No user transcript is sent to the client (server computes ASR on tool turns only).
4. A local energy-VAD interrupt is silent; only a server `barge` plays the interrupted earcon.
5. Mic gated ~0.19 s per thinking tick.
6. GPU and memory metrics are device-wide; MLX peak memory is not logged.
7. Live evidence is one speaker on one machine.
