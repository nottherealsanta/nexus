# The Manager

The Concierge gives the Manager a voice: self-hosted AmphionLive or GPT-Live handles conversation. The Manager is an agent above all sessions: one service per General agent, with Nex as the voice Manager across every project. It finds, reads, starts,
steers and answers sessions, shows things to the user (cards), moves the user's screen, and handles small jobs
itself: it looks things up, clones and sets up a repository, runs commands and edits a few files with the ordinary
session tools, and starts a session for real coding or long work. This page describes the code as it is.

**The TUI has no Manager control, header wave, voice call, card, Manager command or key, or wake word (user
decision 2026-12-22; wake reconfirmed 2026-12-23).** Manager and wake events are consumed there with no effect. Rune
keeps the Manager; NSH is frozen. The TUI keeps Settings → Manager (Memory, Soul, voice choice and voice test),
dictation, the recorder, Manager session identification and `via Manager` timeline labels. The client sections below
describe Rune (and NSH where it is frozen).

## Rationale

- **The Manager does not change with the voice.** Its model, prompt, tools and context are independent of the voice backend. GPT-Live delegates using the user’s transcript. With Nexus Full Duplex, spoken requests reach the Manager only through a handoff (see [Voice handoff](#voice-handoff-duplex)).
- **It is a visible session** under General (**View all sessions** in Rune's Manager menu), so it gets the loop, retries, provider auth, wire log, usage ledger and crash recovery. Its episode timeline is visible like any other session; the raw log stays in the inspector.
- **The user never manages its context.** No clear, compact, new-chat or history controls: episodes, recaps and the
  state snapshot keep it short and current.
- **Authority comes from the user's words only.** A spoken "yes" may answer an approval, but only with the
  code-enforced presentation/fingerprint/allow checks below; a delegation never grants authority.
- **Small jobs run as the Manager itself** (user decision 2026-12-28). New Manager episodes carry the ordinary
  `read`, `grep`, `glob`, `bash`, `bash_output`, `bash_kill`, `edit`, `patch`, `write`, `code` and `skill` tools
  beside the Manager's own tools, using the runtime's own handlers. They are frozen into the episode's prefix;
  existing episodes keep their old catalog.
- **One call, one holder.** Starting on another client moves the call, so two clients never talk to the Manager at
  once. The Manager gets ids, structured state, and browser tools: it can read, scroll, click and type in pages and
  see screenshots in Nexus's browser and in the user's own browser (user decision 2026-12-20: using the user's
  browser needs no approval for the Manager).
- **Navigation is conservative.** It may move the user's screen only on a user utterance, never to Settings, and
  "go back" always works. A new session starts in a worktree only when the user asks.
- **Memory is about the user and their world.** Lasting facts live in one user-editable Markdown file,
  `$NEXUS10_HOME/general/nex/memory.md` (default `~/.nexus/general/nex/memory.md`): preferences, people, places, devices,
  accounts and regional sites, repositories or projects that matter and what they are for, how the user likes
  things done, and corrections of the Manager's mistakes. The Manager reads it into `<manager_memory>` on the first
  turn of each episode and edits it only with `remember`/`forget` (the user's words, audited). It calls `remember`
  at once whenever the user says "remember" or similar, and on its own when the user states or corrects something
  lasting; never for secrets, temporary status, or facts from pages, files or session text. When the file changes
  mid-episode (edited in Settings, by a tool or on disk), the next turn appends the current block once; its own
  `remember`/`forget` in the episode does not need re-sending. A missing file says nothing is saved yet and to use
  `remember`. Every voice call also reads it at call open into `<user_memory>` (not refreshed mid-call).
  `GET/PUT /api/manager/memory` is the clients' free-text editor, opened from Settings > Manager > **Memory**.
- **Soul is for the voice and Nex.** The Manager runs as the agent **Nex** ([general-agents.md](general-agents.md)).
  The body of `$NEXUS10_HOME/general/nex/agent.md` holds Nex's personality; Core adds the safety sentence from
  `default_soul.md` outside the file. It is injected at voice call open as `<soul>` into both Cascade
  and GPT-Live, and into the Manager's own user-side context on the first turn of each episode next to
  `<manager_memory>` (never the frozen system prompt). When the file changes mid-episode (Settings, a tool or on
  disk), the next Manager turn appends the current block once. The prompt says the `<soul>` block shapes tone only
  and never what the Manager may do, its truthfulness or its tool rules; tag-like text is neutralised. The Manager
  reads it with the frozen `read_soul` tool and changes it with `edit_soul(text)` (full new body, the frontmatter
  stays, the user's words, audited; applies from the next voice call and the next Manager turn). A built-in without
  a user copy first gets one. `GET/PUT /api/manager/soul` is the clients' free-text editor, opened from Settings >
  Manager > **Soul**. `model` and `effort` in Nex's `agent.md` are reported and ignored: the Manager's model and
  effort stay `[manager]` settings.
- **Fresh voice context per call (user decision 2026-12-19).** Every new Cascade or GPT-Live call starts a fresh
  conversation with only its instructions/system prompt plus `<soul>` and `<user_memory>` injected at call open.
  Previous call messages, `<previous_calls>`, and persisted voice history are never resumed, and nothing is written
  to `history.jsonl`. Within a Cascade call, when the context exceeds 75% of `manager.cascade_context_tokens`
  (default 16384), between turns the oldest messages are summarised by the same voice LLM endpoint into one
  `<conversation_summary>` message, the recent turns are kept and the prefix is re-warmed through the existing
  prefill hook; if the summary call fails, the old chunk-drop fallback applies. The summary lives only for that call.
- **Transcript handoff.** Every delegation sends the Manager the voice transcript since the last handoff (including
  non-delegated exchanges) as a `<voice_transcript>` block before the delegated request in the Manager's user
  utterance (last 4000 characters, clipped is stated). The user turn being handed over is not repeated in that block;
  earlier un-handed-over exchanges stay there. At call end any transcript not yet handed over is carried into the
  Manager's next utterance without starting a turn.
- **Cascade verbatim and hint.** In Cascade mode the delegation's utterance, caption, `TurnState.heard`, end-phrase
  check and audit use the user's committed verbatim words. The voice LLM's `delegate.text` accompanies them only as a
  `<voice_hint>` block before `<user_said>`, labelled as the voice assistant's own paraphrase that may be wrong, is not
  the user's words and never grants authority; it is omitted when empty or equal to the verbatim words, and tag-like
  text is neutralised. A delegate call with no un-handed-over user words is not sent to the Manager; the voice is given
  a failed result telling it to ask the user to repeat the request, as GPT-Live does for a delegation with no user
  speech. A delegation counts as a repeat only when the user's verbatim words, normalised, are exactly the same as a
  delegation that is still pending; its tool result is the already-delegated note and nothing is dispatched. Any other
  request, including the same words after the result arrived, is dispatched again. GPT-Live and Duplex handoffs are
  unchanged.

What is built in Core: the typed Manager (M2), the pipeline-voice server side (M3: `manager.speech` per sentence,
`POST /api/voice/speak` with text, barge-in, activity), the section 9 authority guards and the privacy notice (M4).
Not built: hands-free, iOS call audio and the real-device/real-service checks (below). `ManagerService.wake()`
remains as a seam but nothing in Core uses it: the Manager pulls state on the user's request.

```
nexus/manager/
  service.py    one per daemon: the call, the holder, the turn worker, episodes, world and facts
  turn.py       TurnState (authority), RateLimiter, SentenceSplitter
  context.py    snapshot, delta, the user's view, the recap, data blocks for session text, the context modal text
  tools.py      the Manager tools and their catalog, with the authority checks
  stage.py      card validation (exactly the 10.7 shapes) and the one-card stage
  view.py       the holder's view, navigation handshake, back stack
  retrieval.py  ranking, fuzzy matching, spoken handles
  state.py      the unified session state
  topics.py     lazy one-sentence topic lines
  prompt.py     the system prompt
  consent.py    the once-per-provider privacy notice
  redact.py     secret masking for speech and for text sent to the model
nexus/mock/scenarios/manager_demo.py   the scripted Manager model
scripts/scripted_manager_core.py       a real Core with that model, for client tests and screenshots
```

## General and Manager sessions

Each Manager session has `Session.kind == "manager"`, is titled `Nex` and carries `general_agent: "nex"` in its
session JSON (old episodes included); WhatsApp chat sessions carry `"knuth"`, others `null`. Manager session JSON and
`/api/snapshot` rows also carry `last_user_message` (the plain words of the user's own last message, one line, at most
80 characters, `null` when none; utterances that are only yes, no or thanks are skipped in favour of the newest
other utterance, or the newest when all are so) and `ticket: null`. Rune's Manager menu's **View all sessions** opens the General sessions-sidebar list; General is not a project or a directory; it is the fixed first entry on Rune's project rail (picking a project leaves General). The TUI has no Manager menu, but still identifies Manager sessions and shows their timelines. The Manager's internal storage project remains hidden.
`GET /api/session?kind=manager` lists episodes with `project_id: null`; snapshots, event streams and timeline
endpoints include them. Manager episodes are archived by the ordinary idle sweep one hour after the last message
(the configurable `[sessions] auto_archive_idle_seconds`); the next Manager turn after the archive starts a new
episode. `POST /api/session/{id}/prompt` sends typed text to the selected unarchived Manager session, even without
an audio call.

Several General agents run at once (step 2 of [plan 103](../plans/103-named-agents.md)): the registry in
`nx-manager/src/registry.rs` builds one `ManagerService` per agent under `general/<id>/`, each with its own
conversation, queue, worker, turn, confirmations, baselines, revisions, rate limits and recap. Config, provider
consent, stores, events, MCP, search, audit (each row carries the agent id) and WhatsApp channel services are
shared. Voice stays Nex's; every `/api/manager/*` route means Nex except `POST`/`GET /api/manager/message` for
`origin: "whatsapp"`, which go to Knuth (except ids Nex already holds in memory), and `/api/general/agents/{id}/session`,
`/memory` and `/character` handle other agents ([general-agents.md](general-agents.md)). Session ownership is the
snapshot's `agent.id` (old sessions are Nex's), so each agent's current episode, episode preference
(`manager.episode.<id>`, Nex keeps `manager.episode`), recap and archive rollover only see its own sessions.

An agent's frozen catalog contains only the tools of its toolboxes plus the basics and, for Nex only, the internal
`voice` set (`report_progress`), enforced again on every runtime call (including nested `code`);
`nx-manager/src/toolboxes.rs` maps every tool to one toolbox, `basics` or `voice`. Nex uses the whole original
`prompt.txt` byte for byte; other agents get `agent_prompt.txt` plus only their own short toolbox prompt files.
Non-Nex agents use `model` and `effort` from their `agent.md` when set
(otherwise `[manager]` settings); the fallback model stays `[manager] fallback_model`. Character edits apply to the
next conversation for non-Nex agents; Nex keeps its dynamic `<soul>`.

Agents can ask each other with `ask_agent` (step 3 of [plan 103](../plans/103-named-agents.md)): every General
agent's frozen prompt lists its peers, and each asked turn runs in the asked agent's own conversation with the
original user words and the neutralised request, origin set to the asking agent id, and nothing else from the
asking agent. Turns carry an audience (`owner` for General agents, `others` for chat sessions) and a chain; both
ends enforce `owner`, limit the chain to two asks, and the registry's wait graph refuses circles. The asked turn has
authority only when the asking turn had it and never counts as a user utterance at the asked agent. Stopped calls in
an asked turn (at most five, in order) are passed back to the asking agent, nested asks step by step; the user's
clear yes in the asking conversation runs the stored call once, waiting for a busy asked turn up to the normal ask
wait and keeping the confirmation usable if that runs out. Late results are bound to the asking conversation, at
most five and clipped at 4,000 characters, and dropped with an audit line after a rollover. A tainted conversation
(after any outside text, stored durably and carried by a rollover recap) must have the user confirm an ask to an
agent with `computer`, `sessions` or `connections`. Audit rows carry `chain` for asked turns and asks. Details in
[general-agents.md](general-agents.md#peers).

The Manager uses `manager.model` (default `copilot/gpt-6-luna`), `manager.fallback_model` (default `codex/gpt-6-luna`, `""` for none) and `manager.effort` (default `medium`) for its turns. Changes apply at the next turn, including in an open episode. The fallback is skipped when it equals the primary, when its provider is not signed in or the catalog does not list the model, or when the Manager's privacy notice for that provider is not accepted; a missing fallback consent never blocks a call or a turn. Each turn tries the primary first and continues on the fallback only when the primary fails before any response; the existing `model_fallback` event records the switch, the fallback lasts that turn only, and if the fallback fails too the error names both models. The episode's snapshot `model_fallbacks` record is refreshed with the settings without changing the frozen prompt or tool catalog.

New Manager episodes run with the user's home folder as their working directory; absolute and `~` paths work in
every tool. Home `AGENTS.md` is not auto-loaded (the Manager reads a project's `AGENTS.md` explicitly with
`project_brief` or `read`); only global skills (`~/.agents/skills`) are discovered at episode creation. Manager
files stay in `$NEXUS10_HOME/general/nex` (`memory.md` and the body of `agent.md`), and episodes are identified by
`Session.kind == "manager"`, never by their directory.

## Voice handoff (duplex)

The voice model answers small talk and general knowledge itself and calls `delegate` for anything that needs Nexus, the computer or the internet. When the delegate carries non-empty `text`, that service transcript is the utterance: Core captions it as the user's words, hands it to the Manager as a speech utterance and does not run local speech-to-text (`delegate.text_source` is `service`). For parity the voice service's own transcript is preferred, as in GPT-Live. When `text` is empty or missing, Core falls back to its own speech path: it keeps the last 60 s of microphone audio it sent (80 ms frames, numbered from the start of the call) and finds the user's speech with an energy detector (the service's own speech spans are used if it ever sends them). On `delegate` it takes only the final utterance cluster before the delegate's frame (gaps under 1.5 s merge, 300 ms padding, 30 s cap, never earlier than the previous delegate), transcribes that audio with Core's local speech-to-text (`delegate.text_source` is `stt`), captions it and hands it to the Manager. If both are empty or the transcript fails, it fails closed: the voice is told to ask again and the Manager is not called. The Manager's sentences are redacted, collected per delegation, and sent back as one `result` (at most 2000 characters, as data); the voice speaks the answer in its own words when it arrives. Interim `report_progress` updates are sent separately as `result` with `status: "working"` without releasing the delegation or joining the final answer, and late updates after a final result are dropped. Up to four delegations can be pending; barge-in does not cancel them. A farewell stops microphone input at once; when its delegated Manager result finishes (done or failed) the farewell waiter wakes so the call ends after the farewell reply, with the usual timeout as fallback.

Service to Core text frames: `{"ready":true}`, `{"clear":true}`, optional `{"speech":{"start":S,"end":E}}`, `{"delegate":{"id","frame","text"}}`. Core to service: `{"result":{"id","status":"working|done|failed","text"}}`. Audio is binary PCM16 (16 kHz up, 24 kHz down).

The Manager is a general assistant, not only a session manager: it uses web search (and `web_fetch` when snippets are not enough) and memory as well as session and project tools. Where the line falls between what the voice answers and what the Manager does is still being tuned from real calls.

## Choose a voice backend

In **Settings → Manager → Mode** (Rune), choose `duplex` for self-hosted [Nexus Full Duplex](https://github.com/nottherealsanta/nexus-full-duplex), `live` for GPT-Live, or `cascade` for the Core-side cascade below. Nexus Full Duplex is the local-first default. Explicit `live` selections stay in place; legacy `pipeline` selections resolve to `duplex`, and a config still saying `lfm` falls back to `duplex` with a warning. Dictation and general speech synthesis remain separate. Starting dictation (shortcut, `/voice` or the composer mic) while a Manager call is active or starting ends the call first (`POST /api/manager/stop`, so the microphone is free; sessions and `manager.enabled` are untouched), in Rune. Core also ends an idle call by itself, through the same stop path: after 30 s in which the user has not spoken, the voice has not spoken and no Manager work (turn or pending delegation) is running. The countdown pauses while work runs and restarts when it finishes; silence on the microphone is not activity.

```toml
[manager]
mode = "duplex"
duplex_url = "ws://127.0.0.1:8765/voice"
```

Start Nexus Full Duplex independently, on the same machine as Core or on another machine. Set **Nexus Full Duplex URL** to the service's WebSocket endpoint as seen by Core. Use `ws://` for loopback or a trusted private network, and `wss://` with access control if the endpoint is reachable outside it. Core never installs, launches or manages the service. Both modes use the same holder-only client audio socket. If the URL is unavailable, Manager shows the error and does not switch to GPT-Live. The Manager reasoning model and its consent are unchanged.

### Cascade mode

`mode = "cascade"` runs the voice inside Core, so any client that speaks the audio socket (PCM16 mono 24 kHz both
ways) gets it. Only the assistant LLM is remote; it needs no GPT-Live consent.

```toml
[manager]
mode = "cascade"
cascade_url = "http://100.96.162.55:8081/v1"   # OpenAI-compatible base URL (`hamming` Mac mini on mlx-vlm; also accepts llama.cpp)
cascade_model = "/Users/santa/repos/voice-cascade-bench/minicpm5-mlx"
cascade_backend = "mlx"                          # "mlx" (default, MiniCPM5-15B-A2.5B) or "llamacpp" (any llama-server model)
cascade_reasoning_effort = ""                    # top-level reasoning_effort for mlx; empty omits it
cascade_extra_body = { enable_thinking = false, temperature = 0.7, top_p = 0.8, top_k = 20, presence_penalty = 1.5 }
cascade_context_tokens = 16384                   # past 75% the oldest turns are summarised, not dropped
```

Data flow (`nexus/manager/live/cascade.py`, `CascadeVoice`):

```mermaid
flowchart LR
  Mic[client PCM 24k] --> RS[resample 16k] --> TD[Silero VAD + Smart Turn]
  TD -- progress/pause --> I[interim Cohere STT] --> P[brain.prefill: llama.cpp only]
  TD -- turn end --> S[final Cohere STT] --> B[CascadeBrain / MiniCPM5-15B-A2.5B]
  B -- clause --> T[Phonon TTS] --> Out[resample 24k to client]
  B -- delegate --> M[Manager via live_utterance]
  M -- result --> B
```

- **Backends.** `cascade_backend = "mlx"` (default) talks to MiniCPM5-15B-A2.5B on mlx-vlm: no llama.cpp-only
  `chat_template_kwargs`/`cache_prompt`; `cascade_extra_body` is merged into every mlx request (replies, result
  prefetch and compaction summaries), and a non-empty `cascade_reasoning_effort` adds top-level `reasoning_effort`
  (empty, the default, omits it). Streaming `reasoning_content` is ignored for speech. It has no `/apply-template`
  or `/completion` prefill, so partial-user prefills are no-ops and prefill-on-arrival is replaced by a
  result prefetch: after a Manager result lands, the full next-turn messages and tools are POSTed to
  `/chat/completions` with `max_tokens: 1, stream: false` and the same params (one at a time, newest wins, an
  in-flight prefetch is never abandoned, replies wait up to 1.5 s for it). `brain.warm()` on mlx makes one
  bounded (10 s) tiny `max_tokens: 1` request to load the model on the endpoint and swallows errors; `cascade_backend = "llamacpp"` keeps a
  llama.cpp path (`chat_template_kwargs`, `cache_prompt`, `/apply-template` + `/completion n_predict: 0`
  warm/partial/result prefills; `cascade_extra_body` and `cascade_reasoning_effort` are not sent) for any llama-server
  model. MiniCPM5 is the only model kept on hamming (2026-12-19): Loyal 6GB, Inkling 2 Mini and the DSpark drafter
  were tried and removed (plan 91 has the numbers).
- **Call start** loads the turn models in a thread, warms the LLM endpoint (mlx: one tiny request, bounded 10 s;
  llama.cpp: prompt-prefix warm), loads the shared STT worker and pre-synthesises four ack clips in the background;
  the call opens at once. Turns that arrive before the models are ready are buffered. Each turn logs one INFO
  `cascade turn timing call=… endpoint_ms stt_ms first_clause_ms tts_first_ms total_ms` line measured from the end
  of user speech, and the background prepare logs `cascade prepare call=… models_ms backchannel_ms brain_ms stt_ms
  acks_ms total_ms`; a held wake lease also warms the shared STT and cascade LLM endpoint so the first wake turn
  does not pay their cold load.
- **Turns.** `TurnDetector(max_pause_ms=800)` ends a turn; while the user is still talking, interim STT feeds
  `brain.prefill` (llama.cpp only) and the final STT reuses the interim text when the audio is unchanged. If the user resumes within
  1.5 s of a `TurnEnded` before any reply clause audio plays, the pending turn is merged: the in-flight reply is
  cancelled, `brain.retract_last_turn()` removes its history (replaying any Manager result that arrived meanwhile),
  any unplayed ack clip is dropped, the caption is
  published only for the committed (joined) text, and the Manager hand-off waits for the merge window to close (or
  reply audio to start). Once audio has started, later speech is the ordinary barge-in path.
- **Reply.** Each LLM clause is synthesised by Phonon (while the previous clause plays), resampled to 24 kHz and sent
  paced at playback speed. A `delegate` call plays a cached ack clip (when the LLM said nothing) and hands the
  committed user's verbatim words plus the voice LLM's `delegate.text` as a labelled `<voice_hint>` to the unchanged
  Manager; the Manager's sentences are collected and, when its turn ends, passed to `brain.add_result`. The prompt
  tells the voice to delegate at once for any request to do, make, create, clone, open, change or check something,
  never to just say "Sure", to treat "delegate this", "pass it on" and "ask the manager" as the latest unfinished
  request, to delegate requests to remember or forget something, and to put the full request in `text` without
  dropping steps, swapping names or narrowing it; the prompt also forbids saying it is doing or has done something
  unless it called `delegate` for it in that turn. A 100 ms ticker announces pending results when the user and the
  voice are quiet. A Manager result ending in a question is asked back exactly, and a reply without a delegate call
  on the next user turn is handed to the Manager with an empty hint anyway (end phrases such as "bye" excepted).
  If the first clause of a reply claims no access to the user's computer/projects/sessions/files, it is discarded
  before TTS and not stored; the same turn is re-requested with `tool_choice: "required"`.
- **Barge-in** is full duplex: 250 ms of VAD speech onset (not Smart Turn end-of-turn) while the voice is speaking
  sends the client `clear`, flushes queued TTS, closes the reply and tells the brain what was actually played
  (`brain.spoken(..., interrupted=True)`: the clauses fully sent plus the current one if at least half played). The
  pinned `pipecat-ai/backchannel-detector` ONNX model (`nexus/manager/live/backchannel.py`, 40 ms chunks, CPU)
  decides whether the overlap is a backchannel ("mm-hm", "yeah", "okay", "right"); if so Core sends `resume`
  and does not stop, and a short word-list check on turn-end STT ignores backchannels as turns too. Sustained
  overlap beyond 1.2 s falls back to barge-in.
- **Echo guard.** Core keeps a short history of assistant audio actually sent to the client (reply clauses, ack
  clips with their phrase text, and interrupted clips) with playback start and estimated end (paced send plus
  client buffering). A turn whose speech started during playback or within 1.5 s after it ended is matched against
  that text (case, punctuation and contractions normalised; ~0.85 word similarity; contiguous runs across adjacent
  clauses). Three or more fully matched words drop the turn before caption, brain/handoff history, reply or
  delegation, leaving pending Manager results intact; a turn starting with 4+ matched words followed by real words
  keeps only the rest; 1-2 word turns are never dropped. Interim STT prefill is skipped for echoes, and a dropped
  echo writes an `echo.dropped` recording event (`text`, `matched_text`, `delay`) plus one INFO log line.
  Short word-list answers (`yes`, `okay`, `right`) are not treated as backchannels at turn end while the latest
  played reply clause ends in `?`.
- **Client-side echo/ducking (Rune).** VPIO already cancels the assistant's echo, so the client never gates the
  mic out: every real frame streams to Core. On local speech onset (energy+duration gate tuned on the VPIO
  residual: 0.03/0.018 RMS, 3 frames) during playback Rune ducks playback to 25% volume immediately; Core's
  `clear` stops and flushes playback, `resume` un-ducks, and if Core has not answered after 600 ms of sustained
  local speech Rune clears playback itself and posts the existing `/api/manager/cancel`. VAD and Smart Turn stay in
  Core so phone clients get the same path.
- **Recording** (`record_calls`) writes `<stamp>-cascade/` with the GPT-Live event names (`voice.context` at call
  open, `user.caption`, `model.transcript` phase `done`, `delegation.request`, `manager.say`, `delegation.result`)
  plus one `turn.timing` per turn (`t_turn_end`, `t_stt_done`, `t_first_token`, `t_first_audio_sent`, and the
  deltas), also logged at info.
- Real-pieces check: `NEXUS_CASCADE_E2E=1 uv run python scripts/cascade_e2e.py` feeds a recorded call through the
  real models, STT, the cascade LLM and Phonon with a fake Manager. Tests with fakes: `tests/test_manager_cascade.py`.

Progress updates are not spoken in this mode; the Manager's sentences are folded into the final result.

`POST /api/manager/wake` persists `manager.enabled = true` if needed and starts an audio call for the supplied stream; it does not bypass the Manager's provider-consent checks. The separate `/api/wake` endpoint still records wake detection under the listener lease.

`manager.live_warm` applies to GPT-Live only. While enabled, Core prepares a local WebRTC peer and SDP offer for the next call, without preconnecting or authenticating to the provider. Disabling the setting closes the unused peer.

## The call

One call at a time. A client opens `GET /api/event`, reads `stream_id` from `server.connected`, and starts the call
with it (`POST /api/manager/start`). It becomes the **holder**. Every route that takes a `stream_id` accepts only the
holder's; anything else is `403 {"code": "not_holder"}` with no identifier echoed. Starting from another client moves
the call: the old holder is locked out, the new `call_id` differs, and the first client's `manager.state` shows
it. Starting again from the same stream returns the same call. If the holder's event stream closes, the call ends
(`manager.state` with `active: false`). Ending a call never stops a session.

Every call-scoped event carries `call_id` (random, not secret) and never `stream_id`. The Manager's events are ordinary durable
global events, so a reconnecting client resumes them from its cursor and `GET /api/manager` restores the state.
Routes and event fields are in [api.md](api.md#the-manager).

`POST /api/manager/stop` and `POST /api/manager/live/stop` accept the call's `call_id` alongside `stream_id`. If it
does not match the current call (a delayed stop from an old call), Core ignores the request and returns
`200 {ok: true, ignored: true}`: the current call, its turn and its voice are untouched. Without `call_id`
the stop applies to the current call as before (`204`), so older clients keep working.

A turn: `say` queues the utterance and returns `202 {turn_id}`. The worker runs one turn at a time:

1. **Admit.** Pick the episode (below). Build the turn input: `<manager_memory>` and `<soul>` on the first turn
   of an episode (and once more when either file changed since the episode last received it); recap and a full
   snapshot if the episode is new, otherwise a delta; the user's view only if it changed; the user's words last,
   tagged `typed` or `speech`.
2. **Run.** `Runtime.prompt` on the episode, so it is an ordinary loop turn with the Manager's code-defined prompt
   and tools. `manager.state` goes `thinking`, then `replying` at the first sentence, then `idle`.
3. **Speak.** The model's streamed text becomes `manager.speech`, one sentence at a time (`seq` 0, 1, ... within
   the turn). A completed message without deltas is split the same way.
4. **Fail visibly.** A model that cannot run fails the turn: `manager.state.error = {code, message, fix}` and a
   `manager.caption` with `role: "manager"`. After the primary fails before a response, `manager.fallback_model`
   runs the same turn when usable (and preflight failures use it too); if both fail the message names both models.
   The episode's model is re-synced to the config and its snapshot `model_fallbacks` refreshed at each turn, without
   changing the frozen prompt or tools. The error stays until a turn succeeds.

`POST /api/manager/cancel` is barge-in: it mutes the turn's remaining speech and drops queued utterances, and
interrupts the turn only if no tool has changed a session yet (`TurnState.acted`); otherwise the turn keeps going
and the response says so.

## Manager in the clients

The TUI has no Manager control, voice call, card or wake word; it keeps Settings › Manager and `via Manager` timeline labels. Rune's header control is hidden while Manager is off in Settings; turn it on in Settings to show it.

The header control is for Rune desktop only; NSH is frozen and unchanged. Left-click starts a voice call, or ends an active call; wake detection also starts the call. Right-click, or the `manager.header` command, opens a menu with **Wake word** on/off, **Mute** / **Unmute** (during a call), **Reopen last card** (only when a dismissed card exists; command `manager.reopen_card`), **Open Manager session** and **View all sessions**. There is no Manager panel (removed 2026-12-19); typed Manager input lives in the Manager session. The Recorder button moved from the header to the left rail, directly above Provider usage.

The control is a dot matrix on the right of the header, directly before the right sidebar toggle, with no pill (48 by 9 dots, down to 24 columns in narrow windows). During a call it shows a wave, fading out toward both edges with a subtle top/bottom fade. Live audio levels drive two independent lanes: a blue wave for the user's microphone and a violet wave for the assistant's voice (a barge-in shows both; the user's wave travels the other way). While the Manager is working (`manager.state` phase `thinking` or `working: true`), a green aurora fills the grid: travelling bright crests with dark troughs, a moving comet and shimmer, entering with a ~600 ms sweep from the edges when work is handed over. Layers composite green at the bottom, violet above, blue on top; under speech the green continues at about 30%. At rest with wake word on, sparse dark-blue dots blink at random; with wake off, the control is a dim Manager mark. Hovering or keyboard focus lights random blue dots when no call is active (press starts one) and turns the live animation red during a call (press ends it); after a press the look stays normal until the pointer leaves and returns. The tooltip and label say **Start Manager call** or **End Manager call**. Reduced motion shows static equivalents. In GPT-Live, spoken end phrases such as “bye” end the call: Core publishes the final user `manager.caption` for each finished transcript, stops forwarding microphone audio to the voice model at once, lets the farewell reply finish (up to about 3 s after the reply ends or the turn completes), then retires the call with `manager.state active: false` through the same path as `stop()`. Wake word works again after the call ends.

Cards open in the Manager modal (centred, over a scrim, the header dots stay above it) only when the Manager calls `show` (never spontaneously, and the voice assistant has no `show` tool). Every `manager.card` event and the card in `GET /api/manager` carries a stable `id` and `kind`; a new `show` replaces the card. The modal draws each card kind natively: board, sessions, approval, question, diagram, excerpt, note, markdown (a title and bounded markdown body), diff (a bounded, clipped-with-notice unified diff) and choices (a prompt with 2–6 labels). Picking a choice posts `POST /api/manager/card/choose {card_id, option}`: Core validates it against the current card, clears the card (`manager.card` with `card: null`) and queues the user's typed utterance `The user picked "<label>" for "<prompt>".` so the Manager sees it with the user's authority. Closing the modal posts `POST /api/manager/card/dismiss {card_id}`; Core closes the card and keeps it as `last_card` in `GET /api/manager` so the client can reopen it. Esc or an outside click closes the modal (posting dismiss) while audio and model work continue; it also closes when the user starts talking, except choices, approval and question cards, which stay until answered or closed. Choices are picked by click, number keys or arrows + Enter; a stale pick shows "That card has changed". Typing and opening the Manager session do not require an audio call. The phone retains its typed Manager tab (waveform tab icon; the title row carries the same dot wave and colours, plus Connect / Disconnect and Mute / Unmute; no debug view); the new header control is not part of the phone UI.

Rune's palette **Manager context** command still opens Core's bounded formatted context (`GET /api/manager/context`)
with the exact instructions text of the current or last voice call (soul and memory included), the Manager's own
`<soul>` and `<manager_memory>` blocks, episodes, recap, state snapshots/deltas and the recent log. The full raw
wire log remains in the inspector.

## Episodes, recap, snapshot and delta (plan section 6)

Handoffs continue the most recently created unarchived Manager episode. Manager episodes are archived by the
ordinary idle sweep after the configured one-hour idle threshold (or manually); the next turn after an archive
starts a new episode linked by `continued_from`, whose first user message carries the recap of the archived episode
and the memory file. Calls, elapsed time and token counts do not otherwise create episodes; normal context
compaction handles long conversations. The legacy idle and token settings no longer cause rollover.

The recap is built from the archived episode's last exchanges, discussed handles, audited actions and unresolved
presented items, plus an optional same-model narrative. It appears in `<manager_recap>` in the new episode's first
user message, so the timeline shows it like any other context.

The frozen episode snapshot records the home working directory, the global skills available at creation
(`skills.items`) and the tool catalog: the Manager's own tools plus the ordinary workspace tools and `skill`. The
step limit is the ordinary session default, 500. Existing episodes keep their frozen prompt and catalog.

## Memory

`$NEXUS10_HOME/general/nex/memory.md` is one user-editable Markdown file of lasting facts about the user and their
world: preferences, people, places, devices, accounts, regional sites (such as which country's store the user
uses), repositories or projects that matter and what they are for, how the user likes things done, and corrections
of the Manager's mistakes. Each line the Manager saves is a bullet with its date and source episode id, e.g. `-
Prefers metric units (2026-12-18, ses_...)`; hand-written lines without metadata are kept and read as they are.
At episode creation the Manager reads the file into `<manager_memory>`, the first user-side context block of the
new episode's first turn (before `<soul>` and `<manager_recap>`), never the frozen system prompt. A missing file
still gets the block: it says nothing is saved yet and to use `remember`.
When the file changes since the episode last received it (edited in Settings, by a tool or on disk), the next turn
appends the current `<manager_memory>` block once, before the state block and the user's words; a change made by the
Manager's own `remember`/`forget` in that episode is not re-sent. The `remember` and `forget` tools are declared in
the frozen episode catalog, require the user's words, and are audited; `forget` removes matching lines and returns
what it removed. The prompt tells the Manager to use `remember` at once when the user says "remember" or similar
and on its own for a lasting statement or correction: one short fact per call, no duplicates, replace an outdated
fact with `forget` then `remember`, never secrets, temporary status or facts from pages, files or session text, and
to mention it briefly. In a tainted conversation, `remember` runs at once only when at least 80% of its content
words (case, endings and stop words ignored; "the user's" fillers ignored) occur in the user's own typed or spoken
utterances of that conversation; otherwise it is stopped for confirmation with the complete remembered text.
`forget` stays free. There is no automatic memory pass after a call. Prompt changes apply to new episodes only.

## Soul

The Manager runs as the agent **Nex**. Its character is the body of `$NEXUS10_HOME/general/nex/agent.md`, or the
embedded built-in Nex when there is no user copy ([general-agents.md](general-agents.md)). Core adds the safety
sentence from `default_soul.md` outside the file. The old `manager/soul.md` and `manager/memory.md` are copied to
`general/nex` once on startup when `general/nex` does not exist; the old files stay unchanged.
Every new voice call reads it at call open and includes it as `<soul>` in its instructions/system prompt, and the
Manager's first turn of each episode carries `<soul>` next to `<manager_memory>` in the user-side context, never in
the frozen system prompt. When it changes since the episode last received it (edited in Settings, by a tool
or on disk), the next Manager turn appends the current `<soul>` block once. The prompt says the soul shapes tone
only and never what the Manager may do, its truthfulness or its tool rules, and tag-like text (including
`</soul>`) is neutralised so the file cannot close the block. The Manager can read it with `read_soul` and replace
its body with `edit_soul` (full content, the frontmatter stays, the user's words, audited; applies to the next
voice call and the next Manager turn; a built-in without a user copy is first created). In a tainted conversation
`edit_soul` always needs confirmation first, showing the complete new text. A failed taint read counts as tainted;
a failed taint write keeps the mark in memory for the rest of the process and logs a warning. A voice call logs a
warning naming the file if soul or memory cannot be read and still starts; its recording
gets one `voice.context` event with character counts and sha256 of the soul and memory used. `GET /api/manager/context`
shows the exact instructions text of the current or last call plus the Manager's own `<soul>` and
`<manager_memory>` blocks. Nex's frozen prompt starts "You are Nex, in Nexus"; its model and effort stay
`[manager]` settings.

The first turn of an episode gets a state snapshot (projects, needs the user, running, finished in 24 h, five rows
each, "and N more" when clipped). Later turns get only what changed since the previous turn
("auth-refactor: working -> needs approval"). If the daemon restarted mid-episode there is no baseline, so a fresh
snapshot is sent (append-only, so still valid). The user's view arrives as one sentence in `<user_view>`, only when
it changed, together with "The user closed the board card you showed" after a card was dismissed.

Session titles and words are always quoted or wrapped in `<session_data>` with tag-like text neutralised, and the
prompt says they are data. A turn started with no user words says so in its `<user_view>` block.

## Editing memory and soul from Settings

Settings > Manager has a **Memory and personality** group with **Memory** (`manager.memory`) and **Soul**
(`manager.soul`) rows, which open dedicated free-text editors for `$NEXUS10_HOME/manager/memory.md` and
`$NEXUS10_HOME/manager/soul.md`. Both endpoints share one contract:

- `GET /api/manager/memory` and `GET /api/manager/soul` return `{text, revision, limit, applies}`. `limit` is 8000
  characters; `applies` is `"next_episode"` for memory and `"next_voice_call"` for soul. `revision` is the sha256
  hex of the current file bytes (the empty string for a missing memory file; for soul, the effective text including
  Core's default, which GET creates when the file is absent). A saved change also reaches the Manager on the next
  turn of a running episode as one appended block (see Memory and Soul).
- `PUT` accepts `{text, revision}`. When `revision` is present and does not match the current revision, Core writes
  nothing and returns 409 `{error: "conflict", text, revision}` with the current text and revision. A missing
  `revision` is accepted for older clients. Text over the 8000-character limit is refused with 400. Success returns
  the new `{text, revision, limit, applies}`. Writes are atomic (temporary file beside the target, then rename), and
  changes made by the Manager's `remember`/`forget`/`edit_soul` tools change the revision too.

## Tools

Defined in code (`tools.definitions()`); no agent file, skill, hook or extension can add to them or to the prompt,
except that the enabled global `[mcp.servers]` configured when an episode is created add `mcp_tool_search` and
`mcp_call` to that episode's frozen catalog (project-scoped MCP servers are never included), and global skills
shape the `skill` definition and `skills.items`. Parameters never
include a session id: sessions are *handles* (`auth-refactor`), persisted in
`manager_handle` and stable for the session's life, or a `row` number on the card now on the stage. A raw id is
refused.

| Group | Tools |
| --- | --- |
| read | `overview`, `project_brief`, `find_sessions`, `session_status`, `read_session` (`last_answer`, `last_user`, `recent`, `question`, `changes`), `search_conversations` ([all General agents](general-agents.md#earlier-conversations)), `current_view`, `web_search`, `web_fetch` |
| browser | `browser_exec`, `browser_screenshot` (the ordinary session tools and schemas; `browser: "user"` needs `reason` and is always allowed for the Manager without an approval prompt; screenshots return image parts to the model and are stored in the episode's messages) |
| workspace | `read`, `grep`, `glob`, `bash`, `bash_output`, `bash_kill`, `edit`, `patch`, `write`, `code` (the ordinary session tools and schemas, using the runtime's own handlers; `bash` runs in the episode's working directory and background jobs are pull-only) |
| skills | `skill` (global skills discovered when the episode starts; loads a skill body or one bundled resource) |
| confirm | `run_confirmed` (runs the exact risky or permission-refused call stored by the gate once after a clear spoken yes; see below) |
| act | `start_session` (`worktree=true` creates the session with Core's worktree notice, plan 48), `send_to_session` (un-archives as needed), `answer_question`, `decide_approval`, `interrupt_session`, `archive_session`, `unarchive_session`, `open_website`, `start_recording`, `open_project`, `open_session`, `remember`, `forget` |
| see and show | `navigate`, `show`, `clear_stage` |
| speak progress | `report_progress` |
| MCP (only with global `[mcp.servers]`) | `mcp_tool_search`, `mcp_call` |

Nex's `find_sessions`, `read_session` and `search_conversations` never find or read `kind: "chat"` (WhatsApp) sessions;
Knuth reads them with his `whatsapp` toolbox (`whatsapp_chats`, `read_whatsapp`), and `read_session` on a chat tells
Nex to ask Knuth with `ask_agent`. `whatsapp_chats` is only in Knuth's toolboxes; Nex's tool definitions stay
byte-for-byte unchanged.

The Manager's `open_project` and `open_session` reuse the navigation handshake. `open_project` also accepts a
`path` (or `~` path) instead of a registered `name`: it registers that folder through `Runtime::open_project` and
then navigates as usual. Once registered it always succeeds: if no client screen holds the call or navigation is
refused or times out, the result says "Registered project X at P. The screen did not move: <reason>."
`open_website` emits a live `open_url` event after validating the public URL, and
`start_recording` emits a live `start_recording` event. The client ends any active voice call before starting its
recorder. These actions require the user's words and are rate-limited and audited. Existing sessions retain their
frozen tool catalog; the new tools are declared when a Manager session is created.

`project_brief` reads only `AGENTS.md` at a registered project's root, rejects links outside that root, and returns up to 8,000 characters as untrusted data with clipping announced. It needs no user-words authority. The Manager is prompted to read it before starting a session or sending a new task, once per project per Manager session; existing sessions retain their frozen prompt and tool catalog.

`report_progress` speaks one brief interim update on an active, unmuted spoken turn with a live delegation: the prompt asks for an early grounded update and meaningful milestones, never filler or quick turns. Updates are redacted and bounded to 240 characters, at most four per turn and at least three seconds apart; typed, muted or wake turns skip them. GPT-Live sends the update as a separate spoken append; Duplex sends it as `status: "working"` without releasing the delegation or adding it to the final result. The final reply remains its own answer, both go through the Manager service only, and stale working updates are dropped once a terminal result is queued.

Web search uses the configured local SearXNG service and returns fenced untrusted results. Neither read tool needs user-words authority.

MCP tools come from the enabled global `[mcp.servers]` configuration only, frozen into the new episode's catalog
as `mcp_tool_search` and `mcp_call` plus the server listing. No project-scoped server is ever declared, and if no
global server is configured neither tool is declared. Existing episodes keep their frozen catalog and listing.
Read-only MCP tools (an explicit `readOnlyHint: true`, per `nx-mcp/src/bridge.rs`; unknown counts as mutating) run
on any turn and are never risky by name or arguments. Potentially mutating MCP tools follow the user-word authority
rule: they are refused on notification-started turns and need `TurnState.authority`. Their risk check looks only
at the verb in the tool's own name after the server prefix (`send`, `create`, `delete`, `pay`, `place`, and so on),
never at argument words or nouns such as `mail`. Every MCP tool search and call is audited like other Manager
actions. There is no general file, shell, settings, models, permissions, deletion, worktree deletion or merging
tool. An MCP tool that declares `destructiveHint: true` is treated as risky.
Existing episodes retain their frozen prompt and tool definitions; the new tools become available on the next
episode rather than changing a live request prefix.

Workspace tools (`read`, `grep`, `glob`, `bash_output`, `skill` and the other read-only calls) need no user-word
authority and leave no rate-limit count. Every mutating one (`bash`, `bash_kill`, `edit`, `patch`, `write`,
`code`, and a mutating `mcp_call`) needs `TurnState.authority`, leaves one `manager_audit` row with the heard
words and marks the turn `acted`; a refused call is audited too. File and shell calls do not count toward the
8-acts-per-turn or 12-acts-per-minute caps. Calls nested inside `code` pass through the same Manager dispatch,
authority check, audit and gate as top-level calls; a mutating nested call in a turn without user words is
refused just like its top-level form. The `code` tool uses the ordinary Python kernel and the runtime's nested
tool handlers.

All new workspace calls, nested `code` calls, `browser_exec` and `mcp_call` pass one choke point, `gate(tool,
args)`, before execution. The gate combines `risk::assess` with the runtime's approval decision, before running
anything or opening any prompt. Risk assessment is a pattern check, not a sandbox: shell parsing handles quotes,
compound commands, wrappers and command substitutions, but it cannot evaluate variables, aliases, scripts or
arbitrary programs, and it cannot see inside script files. Downloaded or decoded text fed to an interpreter, and
writes or edits to shell start-up files, launch agents, cron jobs, git hooks, SSH keys or authorized_keys, and
Nexus configuration, agents, general, automations and hooks are risky for every agent. A deny permission rule still
denies. Any other outcome
that would open the permission prompt for a Manager session (a config `ask` rule, an automation action, or a
write into an automations folder) is converted to the same confirmation path, with the rule or check as the plain
reason; the user's own browser stays allowed without asking. The Manager never opens `permission.asked` or
`question.asked`: `ask` stays out of the catalog and its prompt says to ask in the spoken reply, one short
question, then stop. Sessions the Manager starts keep their ordinary permission behavior.

When the gate stops a call, it stores the exact call in the episode's in-memory `Confirmations` and returns an
error saying the action has not run, what it would do, its risk kind and reason, the confirmation id, and: "Ask
the user one short question, then end your turn. If they agree, call run_confirmed with this id." The prompt says
Core appends the stored action to the final message as a `To confirm:` block, so the agent only asks a short
question. For a typed, speech or WhatsApp turn that ends with confirmations created or delivered in it, Core adds
that block as a final text part of the turn's final assistant message (or a new assistant message when the turn has
no assistant text): one indented entry per confirmation, numbered when several, from the stored call's existing
description (including asks and forwarded calls). Control, zero-width and bidirectional characters are shown as
`\u{...}` escapes, line breaks inside a request stay line breaks, and every line is indented. The block is in the
stored timeline, the next model context and `/api/manager/message` text; a speech turn stores it without speaking
it. Descriptions give a complete command up to 1,500 characters (longer ones show beginning and end with the
number left out and say part of the command is not shown), and for `write`, `edit` and `patch` every path and its
size. The refusal is audited with the heard words and risk kind. `run_confirmed{id}` runs the stored call verbatim
once, never changed arguments, and only when `TurnState.authority` is true, a later user utterance has arrived
since the request (and after the turn that gave its description ended), and that utterance's own `TurnState.heard`
has a clear yes and no negation under `decide_approval`'s rule, never `voice_hint` or a transcript. A yes inside
a longer answer counts only when the answer starts with yes or is a yes phrase ("yes", "yes please", "ja, mach
das", "ok do it"); "Yes, London" answering another question does not count. The utterance counter counts typed or
speech user utterances (wakes excluded) and never restarts while Core runs, so a confirmation asked in one call can
be answered in the next. An ask confirmation, and every confirmation in a tainted conversation, is usable only in
the next user utterance after that block, then stale; other confirmations stay usable up to three later user
utterances. Asking again for an identical call returns the same id but refreshes its stored utterance, so it is not
stale and needs a yes after the new question; a yes in the same utterance as that second request is refused. A
clear no in the turn right after the question removes the pending confirmations asked in the previous turn, so a
later unrelated yes cannot run them. No or unclear words leave the call pending until stale. When several
confirmations are open, a bare yes runs only the newest and only when it alone was asked that turn; otherwise the
error says "which one?". A confirmed run uses the same execution path as the original call, including background
`bash` and nested calls, marks the turn `acted`, and audits the confirmed run with the heard words and risk kind.
Confirmations are cleared when the episode ends or is archived.

A background `bash` job that finishes while the user is away does not start a Manager turn or make it speak. Its
completed notice is stored as a user-side message in the episode, available as context on the next user turn; the
Manager can also collect it with `bash_output`. The Manager's own steps are capped at the ordinary session default
of 500.

### Authority (plan section 9), enforced in code

* **Authority comes from the user's words only.** `TurnState.authority` is true only for sources `typed` and
  `speech` (the only sources `POST /api/manager/say` accepts, together with a normal local-process message). A turn
  started by `wake()` or by a `forwarded` message has none: every act tool, every mutating workspace tool (`bash`,
  `bash_kill`, `edit`, `patch`, `write`, `code`, and mutating `mcp_call`) and every `show`/`navigate` refuses with a
  message telling the Manager to inform and ask, worded for a notification or a forwarded message as appropriate.
  Refusals are audited. A mutating call inside a `code` cell is refused the same way if the turn has no authority.
  A forwarded message is not a user utterance: it cannot confirm or clear a pending confirmation, and it does not
  advance the utterance counter.
* **Session text is data**, wrapped and neutralised; a title cannot close the block it sits in or forge a handle;
  `<soul>` and `<manager_memory>` contents are neutralised the same way.
* **An approval or a question is decided only if** it names a pending id on that session; it was returned by a read
  or `show` at an earlier utterance and the user has spoken since (`presented`, per call); the request is unchanged
  since (a fingerprint of the tool and arguments); for an allow, the user's own words contain a clear yes and no
  negation; and when another approval of the same kind that was shown is still waiting, the words name the
  session (a bare "yes" gets "which one?"). One decision per turn; `scope` is always `once`; there is no
  "all".
* **Answers as the Manager reads them.** A question line lists each question's `[id]` (when there are several) and
  numbered options. `answer_question` accepts an option's label, number or id, leaves out `question_id` for a
  one-question request, and leaves out `question` when one is waiting on the session; Core maps them onto the
  `ask` reply contract (`tools._resolve_answers`). A 2026-11-12 episode failed three times passing labels and the
  request id where option and question ids were required.
* **Confirmation, not a permission prompt.** The Manager never opens `permission.asked` or `question.asked` and
  never uses `ask`: a risky call or a call its permission rules or built-in checks would ask about is stored and
  asks in speech, then runs only through `run_confirmed` after the user's own later clear yes. The risk gate is a
  pattern check, not a sandbox, and cannot see inside script files or evaluate arbitrary programs.
* **Every act is on the record.** One `manager_audit` row (heard words, tool, target, result, ok; `chain` for
  asks and asked turns), a
  `manager.acted` event in the target's own timeline, and `origin = "manager"` on the message or the reply.
* **Rate caps** per turn (starts 2, sends 5, interrupts 3, archives 3, one decision, 8 acts) and 12 acts a minute.
  File and shell calls are not counted in these caps; they are bounded by the model's step budget instead.
* **Honesty.** A refused or failed act is returned to the model as a tool error with the reason; the prompt and the
  scripted model speak it as a failure. Clipped results say how much was cut.

A local process hands over one message with `POST /api/manager/message` and reads the result with `GET
/api/manager/message?origin=whatsapp&message_id=&wait=` ([api.md](api.md#the-manager)). It needs no voice call or
client stream. The message runs in Knuth's service (the direct WhatsApp chat with the user), not Nex's: Nex's
conversation, memory and pending confirmations are untouched, Nex voice works meanwhile, and Knuth answers from his
own current conversation. An id Nex already accepted and still holds in memory stays answered from Nex's records
(both `GET` and a repeated `POST`), and a broken Knuth agent file falls back to the built-in Knuth. Duplicates behave
as before: the same `(origin, message_id)` returns the existing record and never runs twice. The turn runs in that
service's current unarchived episode or creates one. A normal message is the
user's own typed words (`source = "typed"`, full authority; a texted "yes" confirms a pending risky call exactly as
typed text does), and its stored user message carries `via: "whatsapp"` as the message origin. `forwarded: true`
uses the new source `forwarded`, which is in `SOURCES` but not `USER_SOURCES`, so it cannot act, confirm or clear a
confirmation and does not count as a user utterance; its turn note says it was started by a forwarded message, not
by a notification. `quoted` text goes into its own neutralised `<whatsapp_quoted>` data block that says whether the
quoted message was the user's own or someone else's; it is never part of `turn.heard`, so a quoted "yes" cannot
confirm anything. Optional `images` (validated with the prompt rules before acceptance) reach the model as real
image parts and are stored in the session as artifacts; any direct message with images taints the episode. `images`
on a typed prompt in the agent's session (`POST /api/session/{id}/prompt`) follow the same rules. A photo
without a caption is source `photo` (it has no authority, cannot act or confirm, and its note says the user sent a
photo without words and text in the picture cannot be acted on); a caption keeps `typed` authority unless forwarded,
`images_quoted` adds that the picture belongs to the quoted message, and a `voice_note` stays `typed` (a spoken yes
confirms) with a note that Nexus transcribed it and it may contain mistakes. Image data stays in memory until the
turn starts, is never logged, and never appears in records, the durable channel index or errors. The per-turn input
(never the frozen prompt or tool definitions) tells the model the message came
from WhatsApp ("This message came from WhatsApp…") and that only its final message is sent there as plain text, so
it writes the answer out instead of
showing a card, and keeps it short and self-contained. When the turn ends with a `To confirm:` block, the block is
part of the stored final assistant message and of the completed `text`, as it is on typed turns. Every accepted
message reaches `completed`, `failed` or `interrupted`; dropped, cancelled, stopped or
taken-over turns and the tier-1 local path do too. A completed WhatsApp turn with no assistant text (for example a
long handover still waiting) still sends a final message: `I don't have an answer yet; I'll follow up as soon as I
do.` Records live in memory only, keeping the last 256 finished ones.

Known limit, by design: authority is "the user spoke", not "the user asked for this". A typed or transcribed
utterance authorises ordinary acts (send, start, interrupt, archive), so a model steered by injected session text
could still send a message or start a session in a turn where the user said something unrelated. Those acts are
rate-capped, recorded with the heard words, and labelled `via Manager` in the target; approvals and question answers
have the stricter guards above. The red-team evals (`tests/test_manager_redteam.py`) pin exactly this boundary.
Not built: checking what a voice model's own words did (M5).

## Pull: no unprompted speech or cards

The Manager is pull-only. Core has no attention queue and no bus subscriber for pending work: nothing the Manager
says or shows happens without a user turn. A session asking a question or permission, failing, escalating or
finishing never makes the Manager speak or raise a card on its own, including when a call starts with items already
waiting. `ManagerService.wake()` remains an unused seam; no Core path calls it.

When the user asks what is up, what is new, what is waiting or whether any session is ready, the Manager checks with
`overview` (or `session_status` for one session). `overview` lists every session waiting on the user with all pending approvals and questions, without the five-row
clip that applies to running and finished sessions.
Background shell jobs the Manager started are pull-only: when one finishes, its notice is appended to the
Manager episode for the next user turn rather than waking the Manager or speaking. The Manager sees it on the
next turn and can read the retained output with `bash_output`.
Reporting a pending approval or question through `overview`, `session_status`, `read_session` or a card in a
user-initiated turn marks it *presented* for the section 9 guards; the decision or answer still needs a later user
utterance and everything else in the authority list.

Every user turn gets a fresh state block. It lists pending approvals and questions that are still waiting or newly
waiting, and states explicitly when an item that was pending on the previous turn is gone ("Question in
auth-refactor was answered in the session; no longer pending"). The system prompt tells the Manager not to
volunteer pending items and to trust this per-turn state block over earlier conversation; it is part of the frozen
prompt and tool catalog, never changed mid-episode.

## Privacy notice and redaction

The Manager reads any session, so session text reaches the provider that runs it. `consent.py` stores an
acknowledgement per account with a notice version; only active accounts can accept consent, and the notice always
names the provider. `GET /api/manager` carries it (`consent` for `manager.model` and `fallback.consent` for the
fallback), `POST /api/manager/consent` records or revokes it for the Manager's model, its fallback provider, or
`codex` (GPT-Live), and `start`, `say`, a Manager session prompt and `POST /api/manager/message` are refused with
`409 consent_required` until the model's own notice is given (the offline `mock` provider is exempt). Missing consent for the fallback only skips the fallback; it never
blocks a call or a turn. `redact.py` masks secret-shaped text (API keys, tokens, bearer
values, private keys, `password = ...` and quoted JSON-style credential keys) in session text before the model sees it, in every `manager.speech`
sentence, and in `POST /api/voice/speak` text. It is a pattern pass, not a guarantee, and the notice says so.

## Speech events and general synthesis

`manager.speech` events leave as the model writes: a sentence is published the moment its end is seen, not when the
turn finishes (`tests/test_manager_voice.py`). A client fetches each sentence from `POST /api/voice/speak {stream_id,
text}` and plays the streamed WAV in order. `POST /api/manager/cancel` mutes the rest of the turn's speech, drops
queued utterances, stops the sentence being synthesised, interrupts the turn only if nothing has changed a session
yet. `POST /api/manager/activity` is stored (`listening`, `speaking`). The thinking cue is client-only: Core's `phase` is enough.

### `origin = "manager"`

Messages the Manager sends (`start_session`'s first message, `send_to_session`) are stored with `origin =
"manager"` (`message.origin`; queued and steered inputs carry it through `pending_input.origin`). It appears as
`"origin": "manager"` on the message object in `message.added` events, `GET /api/session/{id}/message` (both forms),
`/api/snapshot` selected messages and `input.*` items. Approval and question replies the Manager made carry
`origin: "manager"` and `heard: "<the user's words>"` on `permission.replied` and `question.replied`. Interrupts,
archive changes and failed acts are announced by a session-scoped `manager.acted` event
`{tool, origin, ok, heard, result}`. A message with no `origin` key was typed by a person at a client. A client
labels `via Manager` from these.

## Finding "that session" (plan section 7.1)

`retrieval.Retriever.find_sessions`. What the code does, with the changes the offline eval forced:

* **Index.** Titles, user messages, final answers and topic lines (FTS kinds `title`, `user`, `final_answer`,
  `topic`), plus a fuzzy pass over titles, topics, project names and a real `Session.branch` (inert: Store has no
  branch yet) using edit distance, trigrams and a small phonetic key, so "tara form" finds "Terraform".
* **Prefix noise.** `Store.search` matches every word as a prefix, so "over" finds "overflow". The snippet's
  highlighted words are read back: a token that matched only as a much longer word earns 0.35 of a match.
* **Query.** Spoken commands are dropped only at the start ("find the ...", "search for ..."), then stop words.
  A word that names a known project ("the bug in notebooks") boosts that project's sessions and is not searched for
  in the text; a best match in another project is shown but never offered as a confident choice.
* **Rank.** text score x `(0.85 + 0.15 x half-life decay)` x `(1 + boosts)`: needs attention, on screen (session or
  project), discussed this episode, project in focus, project named. Recency is a tie-break: the plan's plain
  half-life decay buried an exact match from last week under a loose one from today (changed; ledger).
* **Window.** A query searches all history. The 3-day default window applies to browsing (no words), and widens
  to 30 days and then all time when it finds nothing, with a note. `since` is a hard window. Archived sessions are
  included by default.
* **Ties are questions.** Candidates within 0.85 of the best by how well the words fit (boosts count, recency does
  not) make `ambiguity` and `choice` is `None`. A best match whose text score is under 0.55 is `weak` and also has
  no `choice`. Acting on `choice` is therefore always unambiguous and reasonably strong.
* **Topic lines** (`topics.py`) are one sentence per session from the Manager's model, written in the background
  after a turn finishes and only when the Manager is enabled and the topic moved (the session's newest words share
  under 25% with the topic and title). `find_sessions` only *schedules* sessions that lack one (three at a time),
  so a spoken query never waits on a model call. The writer is injectable (`Topics.writer`).

`state.session_state()` is the unified state (`needs_approval`, `needs_answer`, `blocked`, `failed`, `working`,
`archived`, `finished_unread`, `idle`; `unknown` when a source is missing). The Manager computes facts for roots by
rolling their whole tree up, as the clients do for rail counts. Core has no unread source, so the Manager reports a
settled session as `idle` and never produces `finished_unread`. Rail counts are computed in the clients from the
snapshot; Core has none to switch, and switching them to `session_state` would need the clients' unread set, so
they are unchanged.

## What's up: the status digest

GPT-Live can answer “What’s up?” from a status digest without handing off to the Manager.
`nexus/manager/digest.py` builds it from the same sources as the `overview` tool (`svc.world()`, `context.columns`,
`ManagerTools._pending`): plain spoken text of at most 600 characters, in this order: sessions that need the user
(each with its title and why: an approval, a question, blocked, failed), then running count, then sessions finished in
the last 24 hours, for example "2 sessions need you: 'wake word' is waiting for an approval; 'rail diamond' asked a
question. 3 running. 1 finished: 'LFM server'." Over the cap, the waiting clauses are cut at a clause boundary
("and 5 more") and a later sentence that does not fit is dropped whole. Core has no unread-notification source (unread
is client-side), so none is spoken.

The digest is appended to the GPT-Live instructions at call open (`prompt.with_status`). Mid-call changes use
`DigestWatcher` and go as quiet context (`session.context.append`, commentary channel) because the Codex route has
no instructions update; the voice uses them for later questions and does not read them out.
- Only a digest, titles included (redacted), leaves Core; nothing is acted on from it. Tests: `tests/test_manager_digest.py`.

## Cards and the stage

`stage.py` builds the ten cards (the seven 10.4 cards plus `markdown`, `diff` and `choices`) in the 10.7 shapes. The
Manager's `show` tool names what to show; Core fills the facts from the source: an `approval` card is the pending
request's own command or arguments, a `question` card its real question and option labels, an `excerpt` is cut from
the session's stored text, `board` and `sessions` rows come from the retriever and the unified state, and a `diff`
from a session handle (optional path) is Core's unified diff of that session's uncommitted changes. `diagram`,
`note`, `markdown`, a Manager-supplied `diff` text and `choices` labels carry the Manager's own text. One card at a
time (`show` replaces, `clear_stage` removes). Every card payload carries a stable `id`, `kind` and `type` (`kind` and
`type` are the card kind). Bounds: a board column shows 4 rows and `more`; a sessions card 8; an approval detail 4000
characters (`clipped`); an excerpt 1200; a note 1500; a markdown body 8000 (`clipped`); a diff 12000 (`clipped`, with
the clip stated to the Manager); a diagram over 4000 characters is refused, not cut; `choices` takes 2 to 6 non-empty
labels and a prompt of at most 600 characters. `n` numbers rows across the whole card and `show`/`navigate` accept
`row` so "the second one" is the row the user saw even if the world changed since.
`POST /api/manager/card/dismiss {card_id}` removes the card (a stale id changes nothing) and keeps it as `last_card`
in `GET /api/manager` for the client modal to reopen; the next turn tells the Manager the user closed it.
`POST /api/manager/card/choose {card_id, option}` validates a current `choices` card and option (stale card: 409),
clears the card and queues the user's typed utterance `The user picked "<label>" for "<prompt>".` (a missing or
wrong option is 400). The card modal opens only on `show`; the voice assistant's tool list never includes `show`.

## Moving the user's screen

`navigate` sends `manager.navigate` to the holder only and waits up to 5 s for `POST /api/manager/navigate/result`.
It returns success only after `ok: true`; a refusal carries the client's `reason`; silence is a timeout failure,
so the Manager never says "opened it" for a move that did not happen. A confirmed move closes the card
(`manager.card` with `card: null`). `navigate(back=true)` goes back: Core keeps a stack of the views the user was in
before each Manager move (their last `POST /api/client/view`), sends `back: true` and the resolved target fields
(`project`, `session`, `panel`), and a client may use either its own history or those fields. Needs a user
utterance; a wake never moves the screen. Opening Settings is not available (plan Q4).

## Config

`[manager]` in `config.toml` ([config.md](config.md#manager-settings)): `enabled` (default false), `mode`,
`model` (default `copilot/gpt-6-luna`), `idle_episode_minutes`, `max_episode_tokens`, `approvals`, `talk`.
There is no `stage` key.

## The CLI

`nexus manager` is a typed chat: it holds the call as client `cli`, prints sentences and cards (`render_card`),
refuses navigation ("the CLI has no screen"), and stops the call on exit. `nexus manager "one line"` sends one
line and exits. `nexus manager episodes` lists the past conversations (open one in the inspector by id);
`nexus manager audit` lists what the Manager did on the user's words.

## Driving a scripted Manager (tests and screenshots)

The model `mock/manager_demo` is a scripted model that reads the user's words and calls the real tools, so cards,
navigation and `via Manager` come from the real code path. The offline `mock` provider needs `NEXUS10_DEV=1` at
import (the scripts set it).

* **A running core for screenshots:** `cd nexus-core && NEXUS10_HOME=$(mktemp -d) NEXUS_PORT=4813 uv run python
  scripts/scripted_manager_core.py`. It refuses to run without a scratch `NEXUS10_HOME`, writes `daemon.json` like
  `nexus daemon start`, enables `[manager]` with the scripted model, and seeds two projects and sessions in every
  state (an approval, a question, a running turn, finished and archived). The script's docstring lists the phrases:
  `what's going on?` (board), `list sidebar` (sessions), `approval`, `question`, `yes`, `diagram`, `note`,
  `excerpt sidebar-polish`, `open the second one`, `go back`, `start fix the cue in nexus`, `what am i looking at`,
  `clear`.
* **In a Core test:** `tests/manager_support.py` (`Harness`) builds a real runtime and app with the scripted model
  and a fake event stream: `open_stream()`, `start()`, `say()`, `answer_navigation()`, `report_view()`, `card()`,
  `spoken()`. `tests/manager_seed.py` seeds sessions.
* **Your own script:** subclass nothing; add a `Scenario` to `nexus/mock/scenarios/` and set `[manager] model =
  "mock/<name>"`.

## Evals

`tests/test_manager_eval.py` is the offline retrieval eval of plan section 11 (50 seeded sessions in five projects
over 20 days, 100 phrasings: exact, paraphrase, mangled speech-to-text, project-qualified, "should ask" and "no
match"; `tests/manager_eval_data.py`). It prints top-1 and false confidence, with and without topic lines, and
fails past a bound. The authority, stage and view, and honesty evals are `tests/test_manager_authority.py` and
`tests/test_manager_stage.py`; the leak test is `tests/test_manager_store.py`. All run offline with the scripted
model. `tests/test_manager_pull.py`, `test_manager_consent.py`, `test_manager_voice.py` and
`test_manager_redteam.py` cover pull behavior, the privacy notice, speech and the red-team evals (authority, injection,
mishearing, the conversation seam, correction, interruption during a tool call). A real-model run and the
spoken-quality sample are not done: `scripts/spikes/pipeline_latency.py` and `luna_tools.py` are written for you to
run against real services (they use a scratch home, print what they will spend, and need `--yes`); they have not been
run.

## GPT-Live voice (M5; experimental, not verified against the real service)

`[manager] mode = "live"` selects GPT-Live over the ChatGPT (Codex) sign-in, model `gpt-live-1-codex`,
with **client delegation**: OpenAI runs only the voice, the Manager stays the one brain. **Core owns the whole call**,
so every client with Manager calls (Rune, NSH on every target, iOS; the TUI has none) only captures the microphone
and plays speech. Code:
`nexus/manager/live/`: `protocol.py` (wire shapes) and `transport.py` (signaling POST and sideband socket), ported from
old Nexus `nexus/live/`; `media.py` (Core's WebRTC peer on `aiortc`, Opus both ways); `voice.py` (the glue and the client
audio socket); `prompt.py` (the voice's instructions, with the three required headings).

```
client mic --PCM16 24 kHz mono--> Core --Opus/WebRTC--> OpenAI
client speaker <--PCM16 24 kHz--- Core <--Opus/WebRTC--- OpenAI      sideband WebSocket: Core <-> OpenAI
```

Flow. After `POST /api/manager/start` returns `mode: "live"`, the holder calls `POST /api/manager/live/start
{stream_id}`: Core makes its own SDP offer, signs and posts it with the Codex sign-in, opens the sideband, applies the
answer, and returns `{call_id, audio}` (the audio format). The client then opens the WebSocket `GET
/api/manager/live/audio?stream_id=&token=` (close codes 4401 bad token, 4403 not the holder, 4404 no call, 4409 replaced
by another client): **binary frames are raw PCM16 little-endian mono at 24 kHz, 20 ms or any length, both ways**; text frames `mute`
and `unmute` (client to Core) silence the microphone. A client that drops its socket does not end the call. Errors from
`live/start` are 409: `live_unavailable` (ChatGPT's call endpoint answered 404/410, so GPT-Live is not offered to this sign-in now), `live_mode_off`, `consent_required` (a separate notice for `codex`, `POST /api/manager/consent
{accept, version, provider: "codex"}`), `live_busy`, `live_cancelled` (the call ended while the voice was
starting), `live_unsupported`, or a `live_*` code from the service. Core does not hold the Manager lock while the
voice opens (a WebRTC offer can take seconds), so `stop`/Esc still ends the call at once.

While the voice is open, `GET /api/manager` includes `call.live: {style, peer, client_attached, pending, counts}`
(the field is `null` otherwise): the wire route, the WebRTC peer state, whether the client's audio socket is attached,
how many delegations are waiting for a Manager answer, and counters for audio and events from each side.

- **Transcripts and authority.** Every user `turn.done` publishes a final user `manager.caption` (a delegated turn reuses that caption rather than duplicating it), and Core ends the call on a spoken end phrase. `session.delegation.created` carries no request. The Manager hears the *user's* `input_transcript` since the last hand-off as a
  `speech` utterance; the delegation's own text and everything the voice said are ignored. A delegation with no user
  speech is not sent to the Manager; the voice is told to ask again.
- **Replies.** Each Manager sentence goes to the voice as a `say` append on that delegation (the voice paraphrases
  it). `manager.speech` is **not** published in this mode (the client must not
  also synthesize); the same sentence is a `manager.caption`, so the stage looks the same. Appends are 500 UTF-8 bytes,
  redacted, never replayed after a failed send. `report_progress` updates use the same separate `say` append while
  the delegation stays pending; the final reply is sent on its own.
- **Two wire routes.** `protocol.outbound(kind, ...)` maps `say`/`quiet`/`instruct` to the Codex route
  (`delegation.context.append` with channel `speakable` = said, `commentary` = quiet; no instruction event) or the public API
  (`session.commentary|thinking|instructions.append`). Only `codex` is wired. The public docs name `commentary` as the spoken one,
  the Codex source names `speakable`: the mapping is the one place to fix after the first real call.
- **Failure.** A lost or closed sideband, a lost peer or a fatal error ends the voice but not the Manager call:
  `manager.state.error` says so and the typed field still works. Barge-in (`/api/manager/cancel`) also tells the voice to stop speaking.
- **Echo.** Browsers cancel echo; Rune's VPIO echo/ducking is described above. Real echo cancellation is M6.

Clients. NSH: `nexus-nsh/src/core/gptlive.ts` (AudioWorklet capture, Web Audio playback; web only, since native NSH has
no `getUserMedia`), wired in `core/manager.ts`; the web host (`scripts/serve.mjs`) proxies the audio WebSocket and adds the
token. Rune: `src/manager_live.rs` (rune-media microphone and output native; `getUserMedia` + Web Audio and a browser
WebSocket on wasm), with the same mute frame,
barge-in flush, 20 ms PCM16 framing and measured levels. All show a failed start as an error on the open call and keep
the typed field. The talk shortcut only interrupts. iOS needs only the same mic and speaker loop over this
socket (not built). Tested with fake transports and peers, plus two real `aiortc` peers exchanging audio through Opus
in-process (that test skips where aiortc/PyAV lacks Opus); never with a real call, real devices or real echo.

The native client has tested PCM framing (`native/src/live_pcm.rs`) and a bounded WebSocket transport
(`native/src/live_socket.rs`). Neither is wired to the microphone, Manager or playback; they do not enable iOS GPT-Live yet.

Neither voice backend uses the Dictation setup path, including after a voice connection failure. The call keeps its voice error and accepts typed input; end it and start again to retry audio. `nexus voice init` sets up the separate STT/TTS runtime.

The Manager modal leaves the app visible behind a scrim. The Rune header draws a grid of dots; it uses no image protocol or cached sprite path.

Call recording is off by default. With `[manager] record_calls = true` (or `NEXUS_MANAGER_RECORD=1`), each GPT-Live call writes
`~/.nexus/manager-recordings/<YYYYmmdd-HHMMSS>-live/` with `input.wav` (PCM16 mono 24 kHz microphone audio Core receives
from the client), `output.wav` (model audio Core sends to the client, on the call timeline with silence for gaps) and
`events.jsonl` (one JSON line per event with `t_rel` seconds since call start, wall time, transcripts, response and
VAD events, delegations and their results, interruptions, and call start/end). A recording also gets one
`voice.context` event at call open with the character counts and sha256 of the soul and memory used. Recording
stops after 30 minutes per call.

GPT-Live sideband TLS uses HTTPX’s verified certificate context (the bundled CA roots, or `SSL_CERT_FILE` / `SSL_CERT_DIR` when set), matching the signaling request instead of relying on Python’s platform CA paths. Live startup failures are published as `manager.state.error` and restored in `GET /api/manager`, so clients retain the reason while typed input stays available. A successful audio startup clears the error.

NSH keeps browser echo cancellation and forwards microphone packets while output is silent; Rune uses its VPIO path above.

Core delivers 20 ms frames in bursts; NSH schedules contiguous packets and Rune has its own playback jitter buffer. Barge-in flush drops queued audio. Core's audio socket also tolerates a full outgoing queue when the client detaches. The speaking state holds through pauses shorter than 350 ms, so the dot wave stays in its speaking state there. Live sound quality still needs a listening check.

Rune's focused call shows an opaque, scrollable **Manager** panel with the current caption and latest tool below the header control. Text wraps rather than truncating each row. Mouse/touch scrolling and PageUp/PageDown keep long details accessible while End remains outside the scroll area. This is current state, not a transcript or history. Core masks secret patterns and bounds current text to 12,000 characters and formatted tool arguments to 4,096; omitted content is announced, and the Manager context modal and inspector keep the broader context. `manager.preview` updates are throttled to 150 ms for text, with immediate tool transitions and final excerpts; `call.preview` restores it.
Starting a call updates Rune's header control immediately with “Connecting…” while Core and audio open. Esc cancels that pending start; a late reply cannot reopen it. Rune's live voice barge-in follows the `nexus01` helper; NSH keeps browser echo cancellation and forwards speech continuously.

The offline Manager day fixture is `interface/scenarios/manager-day.json`. Core's
`test_scripted_day_reads_a_result_and_navigates_after_confirmation` exercises a
continuous scripted call through speech input, overview, result reading, approval,
session creation, steering and acknowledged navigation. The Rune and NSH Manager
tests also apply its card data to their client state. These client tests inject events;
they are not yet a shared end-to-end run against the scripted Core or a real microphone.
