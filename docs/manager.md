# The Manager

The Concierge gives the Manager a voice: LFM or Codex voice handles conversation and hands deeper work to the Manager ("Concierge + Manager"). The Manager is an agent above all sessions: one per daemon, across every project. It finds, reads, starts,
steers and answers sessions, and it shows things to the user (cards) and can move the user's screen. It is not a
coding agent: its only project-file read is the bounded `project_brief` tool, and it runs no commands. This page describes the code as it is.

## Rationale

- **The Manager does not change with the voice.** LFM, pipeline, GPT-Live and typed input all feed the same model,
  prompt, tools and context; a voice only turns sound into text and text into sound. Typed input is one more voice,
  for quiet rooms and testing without a microphone.
- **It is a visible session** under General (the Manager dropdown's **View all sessions**), so it gets the loop, retries, provider
  auth, wire log, usage ledger and crash recovery. Its episode timeline is visible like any other session; the raw
  log stays in the inspector.
- **The user never manages its context.** No clear, compact, new-chat or history controls: episodes, recaps and the
  state snapshot keep it short and current.
- **Authority comes from the user's words only.** A spoken "yes" may answer an approval, but only with the
  code-enforced presentation/fingerprint/allow checks below; a delegation never grants authority.
- **One call, one holder, no screenshots.** Starting on another client moves the call, so two clients never talk to
  the Manager at once. The Manager gets ids and structured state, not screen images.
- **Navigation is conservative.** It may move the user's screen only on a user utterance, never to Settings, and
  "go back" always works. A new session starts in a worktree only when the user asks.
- **Memory is about the user.** Lasting user facts live in one user-editable Markdown file,
  `$NEXUS10_HOME/manager/memory.md` (default `~/.nexus/manager/memory.md`), read into the first turn of each episode.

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

Each Manager session has `Session.kind == "manager"`. General is the sessions-sidebar list the
Manager dropdown's **View all sessions** button opens (below **Open Manager session**), not a project, a directory or a rail
entry (the rail holds projects only; picking one leaves General). The Manager's internal storage project remains hidden.
`GET /api/session?kind=manager` lists episodes with `project_id: null`; snapshots, event streams and timeline
endpoints include them. Manager episodes are archived by the ordinary idle sweep one hour after the last message
(the configurable `[sessions] auto_archive_idle_seconds`); the next Manager turn after the archive starts a new
episode. `POST /api/session/{id}/prompt` sends typed text to the selected unarchived Manager session, even without
an audio call.

The Manager uses `manager.model` (default `copilot/gpt-6-luna`) and `manager.effort` (default `medium`) for its turns. Changes apply at the next turn.

## LFM voice and warm lifecycle

`manager.mode = "lfm"` is Core's default. The separately installed Python server runs on loopback, in manager tool mode, with offline Hugging Face access; set `NEXUS_LFM_VOICE_DIR` to override its project location. `nexus voice lfm init` installs its runtime and downloads models; `nexus voice lfm status` queries Core. Core starts the supervisor on an audio call, reports loading via `GET /api/manager/lfm`, and proxies the holder's WebSocket and turn checks (forwarding the client's `trailing_ms` query). The default end-of-turn rule is `combo`: TurnSense ≥ 0.60, or after 1200 ms trailing silence Smart Turn v3.2 fp32 ≥ 0.9; the client checks at 380 ms and 1200 ms and sends `trailing_ms`. Interruptions use Trelis behind a 250 ms Silero VAD gate. The LFM server's `delegate` transcript goes to the Manager as a speech utterance, and Core returns the Manager's complete response as `speak`; the client never receives `delegate`. The audio client is the TUI and Rune desktop on macOS (`nexus-voice` crate over Core's `/api/manager/lfm/voice`); web, iOS and the phone layout say "LFM voice needs macOS". LFM speech output is time-stretched to 1.5x speed with pitch preserved (`SPEECH_RATE = 1.5` in `lfm-voice/lfm_voice/server.py`).

The server defaults to the text pipeline (`LFM_MODEL=text`): Cohere Transcribe 2 Nano transcribes the clip, `LiquidAI/LFM3-1.7B-MLX-4bit` routes and chats in one pass (with a deterministic safety net for Nexus requests, status requests and pending replies), and Phonon `hf://gradium/phonon-13.3m-en` (q8) speaks with the Sterling voice from `gradium/phonon-voices`. Delegate answers, status digests and demo tool results are spoken through Phonon too; conversation history is kept as text (transcripts and answers), bounded like before. The text pipeline was chosen over LFM3-Audio on 2026-12-18 from the plan 86 evaluation; `LFM_MODEL=audio2` (LFM3-Audio hears and speaks, Cohere transcript for guards) stays selectable, and `LFM_MODEL=audio` keeps the previous three-pass LFM3-Audio path (`omni` is still available); model and voice constants live in `lfm-voice/lfm_voice/models.py`. The wire protocol and output sample rate are unchanged, and interruption works as before (`cancel` or a new turn stops LLM generation and Phonon). The evaluated alternatives (Smart Turn alone, Pikaia, OpenHRI, LiveKit and the pipecat backchannel detector) are recorded in `reports/`. `python -m lfm_voice download` fetches the configured Phonon model files and the single configured voice file, not the whole voice catalogue.

`POST /api/manager/wake` persists `manager.enabled = true` if needed and starts an audio call for the supplied stream; it does not bypass the Manager's provider-consent checks. The separate `/api/wake` endpoint still records wake detection under the listener lease.

`manager.live_warm` uses the conservative fallback: while enabled in live mode Core prepares a local WebRTC peer and SDP offer, and the next GPT-Live audio start adopts it. It prepares a fresh peer after the call ends. It does not preconnect or authenticate to the provider: a remote call without a holder could emit transcripts and delegations before there is an authoritative user turn or episode. Disabling the setting closes the unused peer. This has only fake-transport tests, not a real-service check.

### Tier 1: Core runs a clear action itself

The LFM server routes only chat, status and a plain `delegate` (`{"type":"delegate","turn":..,"heard":"<ASR transcript>"}`);
A Manager answer for a delegation the LFM server is no longer serving is still sent to the server as `speak`; the server queues it and speaks it later as a late answer when the voice is idle. Core keeps pending answers across new turns and `cancel` barge-ins and drops them only on disconnect or when the server sends `forget_pending` (the user said stop or never mind while a request was pending). Core sends it the `status` digest and nothing else: `{"type":"status","text":<digest>,"pending":<int>}`, where `pending` is the number of pending questions plus approvals that have been shown to the user (the ones the matcher could act on). It is sent on connect and whenever the digest text or the count changes, so the server can send short bare replies ("Yes", "No", "Allow it", "Option one") to Core while something is pending. For each `delegate` on the LFM path (typed input, GPT-Live and the
pipeline voice are unchanged) Core decides deterministically from `heard`, with no model pick
(`nexus/manager/menu.py`, `match`). Candidate actions come from live state (`build_menu`: one per pending question
option, allow/deny per pending approval, relay for up to five root sessions); a candidate carries a private binding
(session, request, option, decision). Core acts locally only when exactly one action matches; none or several is an
ordinary Luna turn.

- **Answer:** the words match an option label (fuzzy and phonetic, so "posters" is Postgres and "SQ light" is SQLite) or
  its number ("2", "two", "option two", "second"; numbers do not count after an ask/tell opening). The question's session
  is named, or is the only one asking, and the words name no other session.
- **Allow / deny:** a clear yes or no (not both; "everything"/"all" never counts). The approval's session is named, or it
  is the only presented pending approval. Bare "Yes" after overview or session_status reported it allows. No other session is named.
- **Relay:** the words open with ask/tell/say to/let … know/check with/remind (after "can you", "please"), name exactly one
  session, and carry no yes/no when that session has a pending approval; no answer or decision matched. When a question
  or approval is pending on that session only "ask ..." relays (a question to it); "tell/remind/say to ..." may be an
  answer, so it is Luna's.
  "Summarize what the docs pass changed" has no opening, so it is Luna's.

A session is named when its handle or title words are heard fuzzily; a session whose whole name was heard outranks one
named by a single word ("a migration" does not name terraform-migration when "auth refactor" is also heard).
The worker then admits the episode and builds the turn input exactly as for Luna, but calls the existing tool
(`answer_question`, `decide_approval`, `send_to_session` with the heard words verbatim), so every authority, shown-first
and rate-cap check, the audit row and `manager.acted` apply unchanged. On success it appends the turn input as a user
message and a short result sentence ("Answered auth-refactor: SQLite.") as an assistant message through the normal
`message.added` path and speaks the sentence as `speak`; the one Manager timeline and Luna's next turn show it. If the
tool refuses or errors, nothing is appended and Luna takes the turn.

`manager.lfm_warm` starts the local LFM server at Core startup and keeps it resident. When off, Core stops it after two minutes without an active Manager call; `NEXUS_LFM_IDLE_SECONDS` overrides the idle delay for tests. Core stops the server on shutdown. Changes to the setting are observed while Core is running.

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

A turn: `say` queues the utterance and returns `202 {turn_id}`. The worker runs one turn at a time:

1. **Admit.** Pick the episode (below). Build the turn input: recap and a full snapshot if the episode is new,
   otherwise a delta; the user's view only if it changed; the user's words last, tagged `typed` or `speech`.
2. **Run.** `Runtime.prompt` on the episode, so it is an ordinary loop turn with the Manager's code-defined prompt
   and tools. `manager.state` goes `thinking`, then `replying` at the first sentence, then `idle`.
3. **Speak.** The model's streamed text becomes `manager.speech`, one sentence at a time (`seq` 0, 1, ... within
   the turn). A completed message without deltas is split the same way.
4. **Fail visibly.** A model that cannot run fails the turn: `manager.state.error = {code, message, fix}` and a
   `manager.caption` with `role: "manager"`. There is **no fallback model** (`[manager] model` is the only model;
   the episode's model is re-synced to the config at each turn). The error stays until a turn succeeds.

`POST /api/manager/cancel` is barge-in: it mutes the turn's remaining speech and drops queued utterances, and
interrupts the turn only if no tool has changed a session yet (`TurnState.acted`); otherwise the turn keeps going
and the response says so.

## Manager in the clients

When Manager is off in Settings, its header button and indicator are hidden. Turn it on in Settings to show them.

Rune's desktop has the same dropdown, cards, typed call and GPT-Live voice (`src/manager_live.rs`); its phone has the typed Manager tab with the same wave and voice controls. In pipeline mode Rune records the Manager's own microphone after `GET /api/voice` says STT is ready; Enter, Space or once more `manager.talk` stops the recording, transcribes it through `POST /api/voice/transcribe` and sends the text as `source: "speech"`. A spoken end phrase ends the call, an empty transcript is not sent, and Esc drops the recording. A pending browser permission answer is tagged with the feature that asked (dictation or Manager), so it can never install the microphone into the other feature. The Rune and NSH header shows **Manager** at rest; a one-row field of gray braille cells replaces that label while the dropdown or a call is active. The field is ten cells wide and three sine-like waves travel across it, lighting only a few of the eight dots in each cell. Idle, thinking, listening and speaking change the waves' speed and brightness (idle slowest and dimmest, speaking fastest and brightest). Waves travel **only while the voice is connected**; a disconnected voice is a frozen, quiet wave (`still`, dimmest) and a muted microphone a frozen flat line (`muted`), both gray and neither asks for animation frames. Idle, thinking and settling stay gray (`text.muted`); while the user speaks the waves are drawn in `manager.listening` (sky) and while the Manager speaks in `manager.speaking` (accent), blended across the 200 ms state change. For listening and speaking the wave height follows the measured voice level (`amp = 0.12 + 0.88 * level`: silence is nearly a flat line, loud is tall); other states keep a fixed height. Reduced motion freezes the field but it still takes the speaker colour; the TUI's ASCII glyph takes it too, and indexed and monochrome tiers use the theme's fallback for the role token. ASCII terminals show one state glyph (`·`, `○`, `◉`). Clicking the label or indicator opens a notification-style dropdown below the first row,
with the current caption, the Manager's card,
a **Tell the Manager…** input, two voice buttons (**Connect** / **Disconnect** and **Mute** / **Unmute**) and **Open Manager session**. The dropdown is borderless and fully opaque; a solid inset input surface makes its focus clear. Everything outside it is dimmed by a 40% scrim (NSH: a semi-transparent backdrop over the viewport) except the header indicator, which keeps full strength (TUI: its cells are restored after the scrim; NSH: the backdrop is cut around its measured box), so the panel owns the screen.

While the GPT-Live voice is connected, resting the pointer on the header indicator shows **Stop**; clicking it stops the voice through `POST /api/manager/live/stop`, the same path as **Disconnect**. Stop also cancels the running Manager turn and drops queued utterances (unless the turn already changed a session, as with barge-in). The control call, the backend session and the typed field stay open. Both clients replace the field with that label while the pointer rests on it (the TUI uses terminal mouse-move events; NSH uses its hover state). Two buttons, each labelled by its action, control audio. **Connect** / **Disconnect** (`manager.audio_toggle`) opens or closes the voice: the label is Disconnect while the voice is connected or connecting. The voice is connected by default, so explicitly opening Manager starts Live immediately and Connect starts it again. Disconnect stops audio while preserving typing and the backend session. **Mute** / **Unmute** (`manager.mute_toggle`, only while the live voice is connected) keeps the connection and the Manager's speech but sends no microphone audio (`mute` / `unmute` on the audio socket); the wave goes gray and still, the caption says Muted, and Disconnect clears it. The same two buttons, and the same wave, are on the phone.
The panel appears immediately while startup shows **Connecting…**. Opening Manager after Disconnect makes no model or audio call.

Type in the dropdown and press Enter to send. With the voice disconnected, the first typed request starts the control call with `audio: false`;
Live consent, the microphone and speech playback are only used when audio is requested. Esc and an outside click
close the dropdown while audio and model work continue. A card can open the dropdown without capturing typing.
With the dropdown closed the session keeps its keys, including its own Escape. The explicit stop shortcut or
`/manager stop` ends the whole control call. Speech stop, turn cancellation and card dismissal remain separate.

**Open Manager session** opens the current persistent backend Manager session inside Nexus. It creates the initial session if necessary, without a model request or audio connection. Audio reconnects
reuse the same session; an open debug view follows
the current episode. Episode events also reach the normal global stream. A text-only `send` prompt to the session runs through the Manager service in that selected session, even without an active voice call. This is not a separate Manager conversation implementation.

The dropdown does not show the Manager's model context or its tools: the session view holds
both spoken and typed turns (each user turn is tagged `speech` or `typed`). On a phone the Manager tab has no
debug view; while voice is on it shows the call's state rather than the spoken transcript, its field never raises
the keyboard by itself, and the tab's icon is a waveform. The tab's title row carries the same braille wave as the desktop header (same states and colours), and the tab has the Connect / Disconnect and Mute / Unmute buttons.

The palette's **Manager context** command still opens Core's bounded formatted context (`GET /api/manager/context`)
with episodes, recap, state snapshots/deltas and the recent log. The full raw wire log remains in the inspector.

## Episodes, recap, snapshot and delta (plan section 6)

Handoffs continue the most recently created unarchived Manager episode. Manager episodes are archived by the
ordinary idle sweep after the configured one-hour idle threshold (or manually); the next turn after an archive
starts a new episode linked by `continued_from`, whose first user message carries the recap of the archived episode
and the memory file. Calls, elapsed time and token counts do not otherwise create episodes; normal context
compaction handles long conversations. The legacy idle and token settings no longer cause rollover.

The recap is built from the archived episode's last exchanges, discussed handles, audited actions and unresolved
presented items, plus an optional same-model narrative. It appears in `<manager_recap>` in the new episode's first
user message, so the timeline shows it like any other context.

## Memory

`$NEXUS10_HOME/manager/memory.md` is one user-editable Markdown file of facts about the user (preferences and
personal details, not projects or sessions). Each line the Manager saves is a bullet with its date and source
episode id, e.g. `- Prefers metric units (2026-12-18, ses_...)`; hand-written lines without metadata are kept and
read as they are. At episode creation the Manager reads the file into `<manager_memory>`, the first user-side
context block of the new episode's first turn (before `<manager_recap>`), never the frozen system prompt. The
`remember` and `forget` tools are declared in the frozen episode catalog, require the user's words, and are audited;
`forget` removes matching lines and returns what it removed. The prompt tells the Manager to save worth-keeping user
facts on its own and say so briefly; prompt changes apply to new episodes only.

The first turn of an episode gets a state snapshot (projects, needs the user, running, finished in 24 h, five rows
each, "and N more" when clipped). Later turns get only what changed since the previous turn
("auth-refactor: working -> needs approval"). If the daemon restarted mid-episode there is no baseline, so a fresh
snapshot is sent (append-only, so still valid). The user's view arrives as one sentence in `<user_view>`, only when
it changed, together with "The user closed the board card you showed" after a card was dismissed.

Session titles and words are always quoted or wrapped in `<session_data>` with tag-like text neutralised, and the
prompt says they are data. A turn started with no user words says so in its `<user_view>` block.

## Tools

Defined in code (`tools.definitions()`); no agent file, skill, hook or extension can add to them or to the prompt,
except that the enabled global `[mcp.servers]` configured when an episode is created add `mcp_tool_search` and
`mcp_call` to that episode's frozen catalog (project-scoped MCP servers are never included). Parameters never
include a session id: sessions are *handles* (`auth-refactor`), persisted in
`manager_handle` and stable for the session's life, or a `row` number on the card now on the stage. A raw id is
refused.

| Group | Tools |
| --- | --- |
| read | `overview`, `project_brief`, `find_sessions`, `session_status`, `read_session` (`last_answer`, `last_user`, `recent`, `question`, `changes`), `search_conversations`, `current_view`, `web_search`, `weather` |
| act | `start_session` (`worktree=true` creates the session with Core's worktree notice, plan 48), `send_to_session` (un-archives as needed), `answer_question`, `decide_approval`, `interrupt_session`, `archive_session`, `unarchive_session`, `open_website`, `start_recording`, `open_project`, `open_session`, `remember`, `forget` |
| see and show | `navigate`, `show`, `clear_stage` |
| MCP (only with global `[mcp.servers]`) | `mcp_tool_search`, `mcp_call` |

The Manager's `open_project` and `open_session` reuse the navigation handshake; `open_website` emits a live `open_url` event after validating the public URL, and `start_recording` emits a live `start_recording` event. The client ends any active voice call before starting its recorder. These actions require the user's words and are rate-limited and audited. Existing sessions retain their frozen tool catalog; the new tools are declared when a Manager session is created.

`project_brief` reads only `AGENTS.md` at a registered project's root, rejects links outside that root, and returns up to 8,000 characters as untrusted data with clipping announced. It needs no user-words authority. The Manager is prompted to read it before starting a session or sending a new task, once per project per Manager session; existing sessions retain their frozen prompt and tool catalog.

Web search uses the configured local SearXNG service and returns fenced untrusted results. Weather uses keyless
Open-Meteo geocoding and a bounded three-day forecast. Neither read tool needs user-words authority.

MCP tools come from the enabled global `[mcp.servers]` configuration only, frozen into the new episode's catalog
as `mcp_tool_search` and `mcp_call` plus the server listing. No project-scoped server is ever declared, and if no
global server is configured neither tool is declared. Existing episodes keep their frozen catalog and listing.
Read-only MCP tools (an explicit `readOnlyHint: true`, per `mcp/bridge.py`; unknown counts as mutating) run on any
turn. Potentially mutating MCP tools follow the user-word authority rule: they are refused on notification-started
turns and need `TurnState.authority`. Every MCP tool search and call is audited like other Manager actions. There
is no general file, shell, settings, models, permissions, deletion, worktree deletion or merging tool.
Existing episodes retain their frozen prompt and tool definitions; the new tools become available on the next
episode rather than changing a live request prefix.

### Authority (plan section 9), enforced in code

* **Authority comes from the user's words only.** `TurnState.authority` is true only for sources `typed` and
  `speech` (the only sources `POST /api/manager/say` accepts). A turn started by `wake()` has none: every act tool
  and every `show`/`navigate` refuses with a message telling the Manager to inform and ask. Refusals are audited.
* **Session text is data**, wrapped and neutralised; a title cannot close the block it sits in or forge a handle.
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
* **Every act is on the record.** One `manager_audit` row (heard words, tool, target, result, ok), a
  `manager.acted` event in the target's own timeline, and `origin = "manager"` on the message or the reply.
* **Rate caps** per turn (starts 2, sends 5, interrupts 3, archives 3, one decision, 8 acts) and 12 acts a minute.
* **Honesty.** A refused or failed act is returned to the model as a tool error with the reason; the prompt and the
  scripted model speak it as a failure. Clipped results say how much was cut.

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
acknowledgement per provider with a notice version; `GET /api/manager` carries it (`consent`), `POST
/api/manager/consent` records or revokes it, and `start` and `say` are refused with `409 consent_required` until
it is given (the offline `mock` provider is exempt). `redact.py` masks secret-shaped text (API keys, tokens, bearer
values, private keys, `password = ...` and quoted JSON-style credential keys) in session text before the model sees it, in every `manager.speech`
sentence, and in `POST /api/voice/speak` text. It is a pattern pass, not a guarantee, and the notice says so.

Native NSH on macOS and iOS provides the same WAV microphone bridge to the Manager pipeline as dictation. The macOS bridge builds, but permission, actual capture and speaker playback have not been verified on a device. GPT-Live native audio remains separate and unavailable.

## Speech (pipeline voice, server side)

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

The voice front end (the Concierge) answers "What's up?" at once from a status digest, with no handoff to the Manager.
`nexus/manager/digest.py` builds it from the same sources as the `overview` tool (`svc.world()`, `context.columns`,
`ManagerTools._pending`): plain spoken text of at most 600 characters, in this order: sessions that need the user
(each with its title and why: an approval, a question, blocked, failed), then running count, then sessions finished in
the last 24 hours, for example "2 sessions need you: 'wake word' is waiting for an approval; 'rail diamond' asked a
question. 3 running. 1 finished: 'LFM server'." Over the cap, the waiting clauses are cut at a clause boundary
("and 5 more") and a later sentence that does not fit is dropped whole. Core has no unread-notification source (unread
is client-side), so none is spoken.

- **LFM**: the proxy sends `{"type":"status","text":digest}` upstream when the connection opens, then after
  `session.status`, `session.created|updated|deleted`, `permission.asked|replied` and `question.asked|replied` bus
  events. `DigestWatcher` debounces to one send per 2 s and only sends changed text.
- **GPT-Live**: the digest is appended to the instructions at call open (`prompt.with_status`). Mid-call changes use
  the same watcher and go as quiet context (`session.context.append`, commentary channel) because the Codex route has
  no instructions update; the voice uses them for later questions and does not read them out.
- Only a digest, titles included (redacted), leaves Core; nothing is acted on from it. Tests: `tests/test_manager_digest.py`.

## Cards and the stage

`stage.py` builds the seven cards of plan 10.4 in exactly the shapes of 10.7. The Manager's `show` tool names what
to show; Core fills the facts from the source: an `approval` card is the pending request's own command or arguments,
a `question` card its real question and option labels, an `excerpt` is cut from the session's stored text, `board`
and `sessions` rows come from the retriever and the unified state. Only `diagram` and `note` carry the Manager's
own text. One card at a time (`show` replaces, `clear_stage` removes). Bounds: a board column shows 4 rows and
`more`; a sessions card 8; an approval detail 4000 characters (`clipped`); an excerpt 1200; a note 1500; a
diagram over 4000 characters is refused, not cut. `n` numbers rows across the whole card and `show`/`navigate`
accept `row` so "the second one" is the row the user saw even if the world changed since.
`POST /api/manager/card/dismiss` removes the card; the next turn tells the Manager.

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

`[manager] mode = "live"` swaps the pipeline for GPT-Live over the ChatGPT (Codex) sign-in, model `gpt-live-1-codex`,
with **client delegation**: OpenAI runs only the voice, the Manager stays the one brain. **Core owns the whole call**,
so every client (TUI, NSH on every target, iOS) only captures the microphone and plays speech. Code:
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

- **Authority.** `session.delegation.created` carries no request. The Manager hears the *user's* `input_transcript` since the last hand-off as a
  `speech` utterance; the delegation's own text and everything the voice said are ignored. A delegation with no user
  speech is not sent to the Manager; the voice is told to ask again.
- **Replies.** Each Manager sentence goes to the voice as a `say` append on that delegation (the voice paraphrases
  it). `manager.speech` is **not** published in this mode (the client must not
  also synthesize); the same sentence is a `manager.caption`, so the stage looks the same. Appends are 500 UTF-8 bytes,
  redacted, never replayed after a failed send.
- **Two wire routes.** `protocol.outbound(kind, ...)` maps `say`/`quiet`/`instruct` to the Codex route
  (`delegation.context.append` with channel `speakable` = said, `commentary` = quiet; no instruction event) or the public API
  (`session.commentary|thinking|instructions.append`). Only `codex` is wired. The public docs name `commentary` as the spoken one,
  the Codex source names `speakable`: the mapping is the one place to fix after the first real call.
- **Failure.** A lost or closed sideband, a lost peer or a fatal error ends the voice but not the Manager call:
  `manager.state.error` says so and the typed field still works. Barge-in (`/api/manager/cancel`) also tells the voice to stop speaking.
- **Echo.** Browsers cancel echo. The TUI has none: it holds the microphone while speech plays unless
  `NEXUS_LIVE_HEADPHONES=1`. Real echo cancellation is M6.

Clients. NSH: `nexus-nsh/src/core/gptlive.ts` (AudioWorklet capture, Web Audio playback; web only, since native NSH has
no `getUserMedia`), wired in `core/manager.ts`; the web host (`scripts/serve.mjs`) proxies the audio WebSocket and adds the
token. TUI: `nexus-tui/src/live.rs` (cpal in, rodio out, `tokio-tungstenite`). Rune: `src/manager_live.rs` (rune-media
microphone and output native; `getUserMedia` + Web Audio and a browser WebSocket on wasm), with the same mute frame,
barge-in flush, 20 ms PCM16 framing and measured levels. All show a failed start as an error on the open call and keep
the typed field. The talk shortcut only interrupts. iOS needs only the same mic and speaker loop over this
socket (not built). Tested with fake transports and peers, plus two real `aiortc` peers exchanging audio through Opus
in-process (that test skips where aiortc/PyAV lacks Opus); never with a real call, real devices or real echo.

The native client has tested PCM framing (`native/src/live_pcm.rs`) and a bounded WebSocket transport
(`native/src/live_socket.rs`). Neither is wired to the microphone, Manager or playback; they do not enable iOS GPT-Live yet.

Live calls never use the Dictation setup path, including after a voice connection failure. The call keeps its Live error and accepts typed input; end it and start again to retry audio. `nexus voice init` installs the pipeline STT/TTS runtime and downloads its models; it does not set up Live calls.

The Manager dropdown leaves the app visible behind a 40% scrim. The header indicator is text in both clients (braille cells; the TUI's ASCII mode falls back to one state glyph), so there is no image protocol or cached sprite path.

GPT-Live sideband TLS uses HTTPX’s verified certificate context (the bundled CA roots, or `SSL_CERT_FILE` / `SSL_CERT_DIR` when set), matching the signaling request instead of relying on Python’s platform CA paths. Live startup failures are published as `manager.state.error` and restored in `GET /api/manager`, so clients retain the reason while typed input stays available. A successful audio startup clears the error.

The TUI starts microphone capture before reporting Live audio ready. Its half-duplex echo guard measures samples consumed by the output device: silent WebRTC packets leave capture open, while audible speech holds it through a 200 ms echo tail. With `NEXUS_LIVE_HEADPHONES=1` the guard is bypassed. Expected audio-device teardown never writes diagnostics into the terminal frame. NSH keeps browser echo cancellation and forwards microphone packets while output is silent.

TUI Live, pipeline speech and notification cues share `audio_output.rs`: playback uses the system-selected buffer size on the default output device, with supported-format fallback on that same device. Rodio's forced fixed buffer can exceed CoreAudio's supported range (reproduced: 2,048 frames requested, 15–960 supported), preventing Manager audio from opening. The ignored hardware check `cargo test --lib audio_output::tests -- --ignored --nocapture` (from `nexus-tui/`) compares the old opener and the system-buffer opener without playing speech. NSH's Web Audio path is unaffected.

The focused call puts the current caption, model context and latest tool in one opaque, scrollable **Manager** panel below the header indicator. Text wraps rather than truncating each row. Mouse/touch scrolling and PageUp/PageDown keep long details accessible while End remains outside the scroll area. This is current state, not a transcript or history. Core masks secret patterns and bounds current text to 12,000 characters and formatted tool arguments to 4,096; omitted content is announced, and the header debug modal and inspector keep the broader context. `manager.preview` updates are throttled to 150 ms for text, with immediate tool transitions and final excerpts; `call.preview` restores it.

Live playback uses an adaptive jitter buffer (a continuous TUI source; NSH schedules contiguous packets), because Core delivers 20 ms frames in bursts. The cushion starts at 120 ms for each call. When playback runs dry mid-speech and more audio arrives within 1.5 s, the cushion grows by 60 ms, up to 300 ms, for the rest of that call; a longer silence is a normal end of utterance and does not grow it. Barge-in flush drops the queued audio but keeps the learned cushion, and the next call starts at 120 ms again. Playback fades in over 5 ms (120 samples) whenever it (re)starts, and the TUI also ramps the last sample to zero over 5 ms when it runs dry, so cuts do not click. Core's audio socket also tolerates a full outgoing queue when the client detaches. The speaking state holds through pauses shorter than 350 ms, so the waves keep their fastest, brightest setting there. These changes have offline tests; live sound quality still needs a listening check.

Calling the Manager draws the header indicator immediately with “Connecting…” while Core and audio open. Esc cancels that pending start; a late reply cannot reopen it. Live voice barge-in follows the `nexus01` helper: without headphones the TUI echo guard still permits microphone RMS above 0.12 during audible playback, allowing the service to detect speech over its reply. NSH keeps browser echo cancellation and forwards that speech continuously. This is a threshold gate, not native acoustic echo cancellation.

The offline Manager day fixture is `interface/scenarios/manager-day.json`. Core's
`test_scripted_day_reads_a_result_and_navigates_after_confirmation` exercises a
continuous scripted call through speech input, overview, result reading, approval,
session creation, steering and acknowledged navigation. The TUI and NSH Manager
tests also apply its card data to their client state. These client tests inject events;
they are not yet a shared end-to-end run against the scripted Core or a real microphone.
