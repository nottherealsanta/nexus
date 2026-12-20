# 87 — The Manager as one assistant: relevant context, memory, works for anything

State: planning (written 2026-12-17). Starts after [86](86-manager-voice-choice.md) (Concierge and voice model
chosen). Request (user, voice, 2026-12-17): "the user just starts the voice Manager and talks about anything — the
weather, the Nexus projects, anything — the Manager searches the web and figures things out for this user. Later the
user connects their location, WhatsApp, calendar, their own services and apps. We just talk to it, and things work."
Also: "it should seem like there is just one session we are talking to", "a `memory.md` to keep things we remember
across many sessions", and the reused-session complaint below.

## What happened (investigated 2026-12-17, read-only on the real home)

- The real home has **one** Manager episode, `ses_1a27fb91d8845bb45a5`, created 2026-12-16 22:09, still in use
  2026-12-17 11:08 (10 messages: "What can you do?" twice, "coffee.", then "search the latest events from Apple").
  The "same session from yesterday" was the **Manager's own episode being reused**; no worker session was steered.
- Cause: `_admit()` reuses the most recently created `kind="manager"` session unless archived
  (`nexus-core/nexus/manager/service.py:776-782, 822-834`); nothing rolls an episode over (`docs/manager.md:160`).
  A recap builder exists (`service.py:836-860`, `context.py:241-317`: last exchanges, discussed handles, audited
  actions, unresolved items) but **has no call site**; `_admit()` passes `recap=None`.
- The Apple request called `web_search`, which failed: the local SearXNG was not running. The Manager said web search
  was unavailable. "Things work" needs search to be available whenever the Manager is. (The user started SearXNG by
  hand afterwards; `http://127.0.0.1:18765/search` answered, 2026-12-17. Nothing starts it automatically yet.)
- No persistent memory exists ("there are no lasting Manager preferences", `docs/manager.md:21-23`). The Manager
  prompt is frozen per episode and no file may extend it (`prompt.py:1-5`, `service.py:794-820`). Plan 77 §45: memory
  is user-pinned, scoped, revocable and visible, never retroactive prefix edits.
- Tools today: Nexus tools plus `web_search` (SearXNG) and `weather` (Open-Meteo). No location, calendar or messaging
  connectors; MCP is not exposed to the Manager (`plans/decisions.md:69`).

## Goal

One assistant to the user; short, relevant context for the model underneath.

- **Episodes stay, invisibly.** A new episode starts when the topic has gone stale (proposed: a new call after
  ≥ 30 min idle, or the first turn of a new day), seeded with the existing recap and the memory. The user never sees
  "new chat"; the General list still shows episodes (one timeline rule: the recap and memory appear in the new
  episode's timeline as the context they are).
- **`memory.md`**: one Markdown file of facts about the user and their preferences (proposed
  `~/.nexus/manager/memory.md`), read at episode creation into the first user-side context block (not the system
  prompt, so the frozen prefix stays intact). The Manager adds to it only with a `remember` tool when the user says
  something worth keeping or asks it to; "forget X" removes. The user can open and edit the file. Each line keeps
  its date and source episode.
- **Anything works**: web search is reliable (Core starts and checks SearXNG); the Manager answers everyday questions itself, uses tools for live data, and delegates
  Nexus work. Connectors (location, calendar, WhatsApp, the user's own apps) come later through one connector
  interface; this plan only leaves room for them.

## Decisions (user, 2026-12-17)

1. **Rollover = the ordinary archive rule.** Manager episodes are archived like other sessions, automatically one
   hour after the last message (today the idle sweep excludes them, `docs/manager.md:54`; that exclusion goes). The
   next Manager turn after an archive starts a new episode seeded with the recap and the memory.
2. **The Manager saves memory on its own** when it judges something worth keeping, and says so briefly.
3. **One memory file for the user**, nothing about projects or sessions: those are added to the context dynamically
   (snapshot, retrieval) as today.
4. **Search always starts with Nexus**: Core starts SearXNG (and checks it) whenever Core runs; no hosted fallback.
5. **Connectors through MCP**, which Nexus already integrates. The Manager gets MCP tools, declared up front at
   episode creation (frozen prefix). This reverses "MCP is not exposed to the Manager" (`prompt.py:1-5`,
   `docs/manager.md:173-190`); record it in `plans/decisions.md` and the porting ledger when it lands.

## Steps

- [x] 1. Rollover: include Manager episodes in the 1-hour idle archive sweep; `_admit()` starts a new episode after
      an archive and passes the recap (`service.py:836-860`, `context.py:241-317`); recap visible in the new
      timeline; tests for reuse within the hour vs. rollover after archive; docs.
- [x] 2. `memory.md` (`~/.nexus/manager/memory.md`, user facts only): loaded at episode creation into the first
      user-side context block, `remember`/`forget` tools (declared up front), automatic saves with a short spoken
      note, user-editable file, docs.
- [x] 3. SearXNG started and health-checked by Core at startup (how it runs today: a container listening on
      `127.0.0.1:18765`); clear spoken failure if it still fails.
- [x] 4. (Orchestrator decision 2026-12-18, open to the user: **global `[mcp.servers]` only**, no project-scoped
      servers; read-only tools run freely; potentially mutating tools follow the Manager's user-word authority rule,
      i.e. only when the user asked for that action in the current turn.) MCP tools for the Manager: which configured servers, declared at episode creation, authority rules for
      side-effecting tools; decisions/ledger rows.
- [ ] 5. Evaluation through Core (reuse 86's `lfm-voice/evals/` suite 15): conversations across an archive, memory
      recall, everyday, web and MCP questions.
- [x] 6. Manager UI (user, voice, 2026-12-18), TUI and Rune together (parity rule). Landed 2026-12-18 (TUI 7007852,
      Rune ab99d6a); per user feedback the waveform is just the dots, no pill:
      - The wake-word toggle and the Manager control become **one control** (one toggle/button, not two).
      - Decided (user, 2026-12-18): **click starts/ends a call** (no dropdown opens); **right-click** (TUI: right-click
        or its menu key) opens a small menu with "Wake word" on/off, "Open Manager panel" (the former dropdown) and
        "View all sessions". While wake listening is on, the idle control shows a faint dot wave.
      - The **Recorder** button (`recorder.open`; composer dictation stays where it is) moves to the **project rail,
        above Provider usage**.
      - Starting the Manager opens **no modal or screen**. It shows a voice **waveform made of dots** that animates
        with the audio: **blue while the user speaks, purple while the Manager speaks**. (User will send visual
        references; refine the look when they arrive.)
      - Saying **"bye"** (or similar) ends the call: the Manager stops listening entirely; no more voice input
        reaches the model until the user starts it again. Core owns the spoken end-phrase check for GPT-Live and LFM
        (`is_end_phrase` in `nexus/manager/service.py`): LFM emits a `transcript` event for every finished user turn,
        GPT-Live captions each user `turn.done`, Core stops forwarding mic audio immediately, lets the farewell reply
        finish (cap ~3 s after the reply ends or turn completes), then runs the same retire/teardown path as `stop()`
        and publishes `manager.state active: false`. Added 2026-12-18 after the Rune LFM "bye" test showed local
        social replies never delegated to Core; clients still keep their pipeline-mode check.
      - Routing (2026-12-18): LFM text-pipeline routing now delegates by default and answers locally only pure
        social/small talk, short standalone acknowledgements, stop/wait/never-mind control phrases and status
        requests with a digest; pending replies still delegate. Any other question, request or follow-up delegates
        immediately before local generation. Slow delegations speak one short rotated acknowledgement once per
        turn; local prompts no longer see session/project facts; near-duplicate consecutive sentences are dropped
        from local replies. A new turn while a delegation is pending delegates as well, and Core keeps the
        earlier pending answer for late delivery. Tests in `lfm-voice/tests/test_routing.py`.
- [ ] 7. **Dynamic information (design only for now; discuss with the user after steps 1–6 land).** The Manager
      can show things on screen in a transparent overlay while it talks: an image it searched for ("show me an
      image of X"), a Mermaid diagram ("how does this work?"), or other content. Open questions: the tool that puts
      content on screen (declared up front, frozen prefix), which content types (image, Mermaid, Markdown, links),
      how the overlay is dismissed, how it appears in the timeline (one timeline rule: what is shown is also in the
      model's context), and mobile scope. Do not implement before the user decides.
- [x] 8. Browser tools for the Manager (user decision 2026-12-20): `browser_exec` and `browser_screenshot` reuse
      the ordinary tools and schemas in new episodes' frozen catalogs; screenshots reach the model as image parts
      and stay in the episode timeline; `browser: "user"` needs `reason` but is always allowed for Manager
      episodes with no approval prompt. Existing episodes keep their frozen tool catalog.
