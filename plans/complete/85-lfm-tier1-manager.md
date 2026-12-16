# 85 — LFM handles simple Manager actions locally (tier 1); one Manager timeline

State: complete (2026-12-16). Builds on [84](../84-lfm-manager-voice.md).

## Idea (user, 2026-12-16)

The Manager is an inbox plus commands that Core runs. Models only turn words into commands. Three tiers, one assistant,
one timeline:

| Tier | Who | Does |
| --- | --- | --- |
| 0 | Core code | attention lines, status digest, authority checks, audit, the timeline |
| 1 | local LFM | picks one line from a menu Core builds: answer a pending question, allow or deny an approval, send the user's words to a session, status, chat |
| 2 | Luna (`manager.model`) | starting sessions and anything open-ended or multi-step, with all Manager tools |

## Decisions

1. **Core matches, LFM routes (user, 2026-12-16, option A).** LFM keeps its original router (chat, status, hand to
   the Manager). For every hand-off Core matches the transcript against what is waiting (option label or number with
   sound-alike matching; clear yes/no plus a session; "ask/tell <session> …") and acts locally only when exactly one
   action matches; otherwise Luna. Superseded: an LFM-picked numbered menu (end to end 2/22 wrong actions, 3/10
   local, chat misrouted to status).
2. **Core runs matched actions** through the existing Manager tool code (`answer_question`, `decide_approval`,
   `send_to_session`) in the Manager worker, with the same `TurnState`, presented/fingerprint/affirmation checks, rate
   caps and audit. A relay sends the ASR transcript verbatim. A words guard (option label or number; fuzzy session name)
   runs first.
3. **Refusal or doubt goes to Luna.** A stale menu, failed guard or refused tool runs a normal Luna turn.
4. **One timeline.** A local action appends the same turn input Luna would have received and a short result message
   to the current Manager episode, so the timeline and Luna's next turn show it. No client change.
5. Starting a session stays with Luna (project choice, project brief, worktree). Typed input always goes to Luna.
6. **Core stays strict; Luna handles mishearings (user, 2026-12-16).** No looser sound-alike matching in Core: an
   uncertain transcript goes to Luna as `<user_said source="speech">`, and its prompt already says names may be
   misheard. Slower, not wrong.
7. **LFM hands more to Core.** A router tool call dropped by the guards is still delegated unless the words are
   social or filler; with `status.pending > 0`, a short clip is transcribed and decision words ("Yes", "No",
   "Option one") are delegated. A bare "Yes" with nothing pending goes to Luna.

## Evidence so far

Offline probe of LFM3-Audio-2B with tool calling (`lfm-voice/checks/manager_lite_probe.py`, 20 cases, 80 runs):
57/80 right tool, 0 false actions, median routing 0.83 s. Weak on chat in single-turn runs and on choosing between read
tools; hence the menu.

## Steps

- [x] 1. Core: candidate actions, local execution with Luna fallback, words guards, timeline messages, tests
      (merged 0761c1eb).
- [x] 2. LFM menu routing (merged, then measured end to end and superseded by decision 1).
- [x] 2b. Remove LFM menu routing (10bd6dfc); Core deterministic matcher on LFM hand-offs (64787e44). End to end
      with the real LFM server, synthesised speech and Core's matcher: 22/22 correct, 0 false actions, 10/10 local
      (one run). Known limit: a sentence naming one session fully and another by one word counts only the first.
- [x] 2c. Wider testing. 4 macOS voices x 38 utterances (`nexus-core/scripts/spikes/tier1_e2e.py`): 139/152
      correct, 0 false actions, 12 safe fallbacks to Luna (mishearings), 1 miss; routing median 0.74 s, p90 1.06 s.
      Matcher rules added on the way: "tell me" is not a relay; two requests go to Luna; a relay needs the whole
      session name; while something is pending on a session only "ask …" relays; decisions never fire inside a
      request.
- [x] 3. Real Core (`nexus-core/scripts/spikes/tier1_core_e2e.py`, scripted Manager model, scratch home): 8/10.
      Local allow, deny, bare "Yes", bare "No" and "Option two" changed the real session with no model turn and
      showed in the Manager timeline. The 2 failures ("dictation queue", "sqly") were mishearings that went to the
      scripted model, which cannot interpret them.
- [ ] 3b. Skipped: the user accepts mishearings going to Luna. The same two mishearings with the real Luna were approved (2026-12-16) but blocked: a scratch home has no
      Copilot credential (`<home>/auth.json` only). Needs a device-flow sign-in in a scratch home, or the user's
      explicit choice to copy the `copilot` entry.
- [x] 4. Live check by the user with the microphone (user, 2026-12-16: works).
- [x] 5. Transcription engine for hand-offs. LFM transcribes only on hand-off (and short clips while something is
      pending). Compared with Core's Parakeet Redux on 152 cached clips (`nexus-core/scripts/spikes/stt_compare.py`):
      LFM WER 15.0%, names 50/104, 223/303 ms; Parakeet WER 18.1%, names 43/104, 89/106 ms. Kept LFM.
- Test clips are synthesised once and cached (`nexus-core/scripts/spikes/voice_clips.py`, distnoted watchdog): on
  2026-12-16 hundreds of `say` processes likely drove `distnoted` to 42 GB (with MonitorControl/BetterDisplay
  reacting to coreaudiod notifications) and the machine ran out of memory.
