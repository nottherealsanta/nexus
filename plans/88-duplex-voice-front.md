# 88 — A full-duplex voice front with its own tools, and the Manager behind it

State: planning (written 2026-12-18, from the user's voice request after three bad LFM test calls). Follows
[87](87-manager-one-assistant.md) (steps 1–6 landed; step 7 "dynamic information" waits for the user).

## Request (user, 2026-12-18)

"Use GPT-Live, which we already have set up, or a full-duplex model running at some endpoint (maybe local; doesn't
matter for now). It should be allowed some tool calls itself, full duplex, and it should be able to invoke the Manager
agent." The user wants the voice to feel natural and fast, with the voice model independent enough to do simple
things itself.

## Why (evidence from the 2026-12-18 calls)

Latest call: LFM session `~/.nexus/lfm-voice/sessions/1797581010`, Manager episode `ses_1a2880cf9652262a5e9`
(13:33–13:36). Today the LFM text pipeline (local 1.7B model plus Phonon TTS) hands nearly everything to the Manager.
The Manager is `copilot/gpt-6-luna` at **medium** effort, with each model step taking 4–5 s.

| User said | What happened | Cause |
|---|---|---|
| "Hey there, how is it going?" | 9 s; Manager called `session_status` before replying | greeting delegated |
| "weather in Bangalore right now?" | 15 s; first geocode hit Bangalore Town, Pakistan; second call | weather tool geocoding, no home location |
| "next week's weather?" | "I can only see a three-day forecast" | `forecast_days: 3` in `nexus-core/nexus/manager/tools.py` (~450) |
| "Hold on." | delegated, 5 s, "Sure, take your time." | control phrase not local |
| (every later turn) | "Shall I go on with the story?" appended | `lfm-voice/lfm_voice/text_pipeline.py` ~797: `ask_after` stays true for every turn once a reply sits on the resumable stack |
| "Can you open the settings page?" | refused | rule "never to Settings" (docs/manager.md, plan Q4) |
| "move to the project … inverse meat proxy" | `open_project` → "the client did not confirm the move in time" | Rune navigation handshake not confirming |

Earlier calls the same day: the local model guessed facts about sessions; a 16.02 s turn hit the server's 16 s limit
(now 48 s); the Rune LFM session race left the control dead (fixed); the Manager interrupted itself through echo
(fixed with an echo gate in `nexus-voice`). Voice latency is fine (acknowledgements in about 0.3 s). The slowness and
wrong answers come from routing everything through a reasoning agent and from weak tools.

## Goal

```mermaid
flowchart LR
  U[User] <--> V[Duplex voice model]
  V -->|direct, fast| T[Voice tools]
  V -->|multi-step Nexus work, async| M[Manager agent]
  M -->|result, spoken when ready| V
```

- **The voice front is full duplex**: overlap, barge-in, backchannels. It owns the conversation.
- **It has its own fast tools**, executed by Core with no Manager round trip: weather (forecast up to 16 days,
  defaulting to the user's location from memory), web search, session status / find sessions / last answer of a
  session (read-only), open project / session / panel, read memory. Every tool keeps the Manager's existing
  authority and audit rules.
- **It invokes the Manager** (the agent in `nexus-core/nexus/manager/service.py`) for multi-step or side-effecting
  Nexus work: messaging or steering a session, starting work, approvals, anything needing several reads. The handoff
  is asynchronous: the voice says it is on it and keeps talking; the Manager's answer is spoken when it arrives
  (reuse the late-answer path). The voice never claims a result before the Manager reports it.
- **One backend interface, two backends:** GPT-Live now (`manager.mode = "live"`, `nexus-core/nexus/manager/live/`:
  `protocol.py`, `transport.py`, `voice.py`, `prompt.py`), and a generic full-duplex endpoint later (a local or
  remote speech-to-speech model behind the same interface). LFM stays as the offline fallback mode.

## Steps

- [ ] 1. Quick fixes, independent of the new front:
      (a) the "Shall I go on with the story?" bug: ask only right after a long-form reply was actually cut;
      (b) greetings and hold-on/wait handled locally in LFM;
      (c) weather: `forecast_days` up to 16, home location from `memory.md`, better place disambiguation;
      (d) Manager effort `low` for voice turns;
      (e) Rune `open_project` navigation confirm;
      (f) Settings navigation, only if the user approves.
- [ ] 2. Voice tools in Core: one catalog for the voice front (`nexus-core/nexus/manager/voice_tools.py` or
      similar), reusing the Manager tool implementations and authority checks. Declared up front per call.
- [ ] 3. GPT-Live backend gets those tools plus `ask_manager` (async), as function tools if the GPT-Live API
      supports them, otherwise through its delegation channel. Rewrite `live/prompt.py` ("You have no tools of your
      own" goes).
- [ ] 4. Backend interface for a generic duplex endpoint (config: URL, auth, audio format, tool protocol), with a
      mock backend for tests.
- [ ] 5. Timeline and context: every voice turn, voice tool call and Manager handoff appears in the Manager
      episode's timeline in order (one timeline rule).
- [ ] 6. Evaluation: a scripted conversation set (greeting, weather now/next week, web question, session status,
      "message that session …", open project, interruption mid-answer, bye) with latency per turn; record before/after.

## Decisions needed from the user

- Settings navigation by voice (reverses plan Q4)?
- Default mode: GPT-Live (cloud audio) with LFM as fallback?
