# 11 — Demo video (3–5 min): a person walks through Nexus

**Status:** Not started. **After:** 09 (features final, so the 0.25 IDE features can appear). Parallel with 10; the
README/homepage swap goes out with or after 10.

Moved from 0.24 on 2026-12-22 and changed by the user: the ~1:39 promo cut from
[24-release/09-video.md](../24-release/09-video.md) is **replaced by a demo video**. Its tools, voice and rules still
apply (read that file's "Tools" section); its script, scenes and edit are not reused.

> Instead of promo video, it should be a demo video. It can be 3 to 5 mins long. It should be as if a person is
> speaking and explaining all about Nexus. We should be able to show all the features of Nexus. Starting multiple
> sessions, looking at and messaging subagents, using speech to text live, using manager, browser and terminal. Trying
> to change model and show the warning, talking about auto archiving. And other features. Let's use a demo project
> (not call it demo — something that may need browser itself); to showcase another project we can show Nexus itself and
> say Nexus is built with Nexus — showing Nexus web itself being in the in-built browser.

## Style

- **A person walking through Nexus** (user, 2026-12-22): one narrator showing a colleague their setup, moving
  through the app and every feature on screen in one continuous walk-through. First person ("I'll start three
  sessions…"), conversational, explains *why* as well as *what*. Not ad copy, no montage.
- **Subtle music** in the background the whole way through, well under the voice (ducked under narration; the voice
  always clear).
- Real screen recordings of real Nexus against scratch Cores; the cursor and typing are visible; cuts follow the
  narration. Zooms only where text would otherwise be unreadable (never crop text mid-line — a nit from the promo).
- 3–5 minutes, chapters with on-screen titles (also usable as YouTube chapters).
- Wording rules (from 24/09): never say "Rune" (say desktop app, web app, terminal, phone app); say "Nexus Core",
  never "server"; Nexus runs on your own machine.

## Projects on screen

1. **Tidewatch** — the main project: a small tide-times web app (local dev server; a map of stations, a tide chart,
   a station page). It needs a browser to check, which is the point. Never called "demo" on screen, in the repo name,
   paths or session titles. Built for the video in a scratch directory (a real, runnable app with a couple of real
   bugs/feature gaps the agents fix on camera).
2. **Nexus itself** — "Nexus is built with Nexus": the Nexus repository as a project with its sessions and plans,
   then **Nexus web opened inside Nexus's built-in browser** (Nexus showing Nexus). Use a copy/checkout of the repo
   in the scratch setup and a scratch `NEXUS10_HOME`; no real sessions, personal paths or secrets on screen.

## Chapters (target ~4:00; timings are a guide)

| # | Chapter | Shows | ~ |
| --- | --- | --- | --- |
| 1 | What Nexus is | Desktop app open on Tidewatch; Nexus Core on your machine; one sentence on why | 0:20 |
| 2 | Several sessions at once | Start three sessions on Tidewatch (fix the chart bug, add a station search, write tests); tabs, sidebar status, they run in parallel | 0:30 |
| 3 | Speech to text, live | Dictate the next prompt; words appear live in the composer; send | 0:15 |
| 4 | Sub agents | The root agent sends out scout/build sub agents; Subagents chip and popover; open a sub agent's timeline; **message it** (steer), mention queue/interrupt; live duration on the card | 0:35 |
| 5 | Changing the model | Open the model picker mid-session, pick another model, **the cache warning** appears; explain it (the provider caches the conversation prefix, switching re-reads it) | 0:20 |
| 6 | The built-in browser | Open Tidewatch's dev server in a browser tab; the agent drives and checks it; leave a comment on an element; the agent fixes it; reload shows the fix | 0:35 |
| 7 | Terminal | Shell/terminal dock in the desktop app; then the terminal client on the same Nexus Core showing the same sessions; close the app, work keeps going, reopen | 0:25 |
| 8 | The Manager | Talk to the Manager by voice; it starts a session (`via Manager` in that session's timeline) and answers aloud | 0:30 |
| 9 | Auto-archiving | Finished, idle session trees archive themselves after an hour (configurable, `0` disables); Show archived; nothing is lost | 0:15 |
| 10 | More, quickly | Short beats with narration: worktrees, code mode, Quick Open / diffs / Source Control (0.25), `/btw`, usage, providers, recorder, phone app | 0:30 |
| 11 | Built with Nexus | Switch to the Nexus project: its sessions and plans; open Nexus web in the built-in browser — Nexus inside Nexus; closing line | 0:25 |

## Decisions (user, 2026-12-22)

- Tidewatch as the example project is fine.
- The user reviews the script (round 1) before anything is recorded.
- Real model calls are approved, **but only one real run**: everything is rehearsed and reviewed beforehand so the
  real capture happens once. No re-runs against a real provider without asking.

## Do

1. **Round 1 — script + storyboard** in `~/nexus-film-demo/` (outside the repo): `script.md` (the full narration,
   word for word, with chapter timings), `storyboard.md` (one row per shot: what is on screen, how it is captured,
   which parts need a real model), `tidewatch-plan.md` (the app, its bugs, the exact prompts used on camera, what each
   agent is expected to do). **Stop for the user's review before recording.**
2. **Round 2 — build and rehearse (no real calls):** build Tidewatch and check its bugs reproduce; scratch Cores
   (`NEXUS10_HOME` scratch, never `~/.nexus`); a capture script per shot. Rehearse the whole capture end to end with a
   scripted/fake provider, review the rehearsal footage (framing, timing, readability, nothing private on screen) and
   fix everything before the real run. Tell the user the real run's model and expected cost before starting it.
3. **Round 3 — the one real run:** record every real-model shot in a single pass from the rehearsed scripts: real
   sessions, sub agents, browser fixes, model switch, Manager (cascade mode, Nexus's built-in TTS for the Manager's
   voice, user lines via `POST /api/manager/say` voiced by Caramel female, as in 24/09). Keep all raw footage so the
   edit never needs a re-run. UI-only shots (pickers, archive toggle, terminal) may be re-captured freely.
4. **Round 4 — voice and edit:** narration with Caramel-2 (one voice, natural pacing; best-of takes); subtle
   background music bed (ACE, ducked under the voice), mix -16 LUFS, true peak ≤ -1 dBTP; chapter titles; captions
   file (`.srt`).
5. **Round 5 — checks and outputs:** OCR every second (no scratch/personal paths, no "Rune", no "demo", no secrets);
   master in `homepage/video/final/` (gitignored); a small web version, preview GIF and poster for the README,
   replacing the promo's (`docs/images/readme/`); update the README video section (24/08). The homepage embed and
   any YouTube/R2 publish wait for the user.

## Done when

- The user approved the script (round 1) and the final cut.
- 3–5 min; every chapter above is in it with real footage.
- README shows the demo (preview GIF → web video) instead of the promo; master on disk; captions file exists.
- Scratch Cores and worktrees cleaned up; the capture/edit pipeline kept in `~/nexus-film-demo/pipeline/` with paths
  that still work for a re-edit.
