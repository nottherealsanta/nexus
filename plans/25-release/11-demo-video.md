# 11 — Demo video (3–5 min): a person walks through Nexus

**Status:** In progress (2026-12-22): script approved; building the app, scripted models, voice and edit tools.
**After:** nothing. It records the app as it is now; 0.25's IDE features (Quick Open, diffs, Source Control) are left out
unless they land before the final capture. The README swap goes out when the user approves the final cut.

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
- Real screen recordings of real Nexus against scratch Cores, as realistic as possible; the cursor and typing are
  visible; cuts follow the narration.
- **Zoom and highlight** (user, 2026-12-22): when something small or intricate is shown, the camera eases into it and
  the item is highlighted by dimming everything else. Never crop text mid-line. Capture at 2x so zooms stay sharp.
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

## Chapters (target ~4:45, hard limit 5:00; the recorded voice sets the timings)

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
| 10 | What it connects to, and how it runs | Providers and models, MCP servers, build/orchestrate agents, allow/ask permission with an approval card, the Manager's voice modes | 0:35 |
| 11 | More, quickly | Short beats: worktrees, code mode, `/btw`, phone app | 0:15 |
| 12 | Built with Nexus | Switch to the Nexus project: its sessions and plans; open Nexus web in the built-in browser — Nexus inside Nexus; closing line | 0:22 |

## Decisions (user, 2026-12-22)

- Tidewatch as the example project is fine. The script is approved; chapter 10 was added after approval because the
  user asked to show what Nexus connects to and its modes of operation.
- **No real model calls: scripted replies under real model names** (replaces "one real run"). Core, tools, file edits,
  tests, browser and clients are real; only the model's replies are scripted. The masking lives in the film pipeline,
  never in the product. The narration makes no claim about a model's speed or quality.
- The narrator is the user, voiced by Caramel-2; the same voice speaks the dictated prompt and the Manager request.

## Do

1. **Round 1 — script + storyboard** (done) in `~/nexus-film-demo/`: `script.md`, `storyboard.md`,
   `tidewatch-plan.md`.
2. **Round 2 — build, in parallel:** Tidewatch with its bugs and a tested solution for each; the scripted-model Core and
   capture rig; narration (Caramel-2) and music (ACE); the zoom/highlight edit tools. Scratch Cores only
   (scratch `NEXUS10_HOME`, never `~/.nexus`).
3. **Round 3 — capture:** every shot against the scripted Core, timed to the recorded narration, reviewed for framing,
   readability and privacy, and re-shot as needed. The Manager answers in Nexus's built-in voice.
4. **Round 4 — edit:** zooms and highlights, chapter titles, very soft music ducked under the voice, mix -16 LUFS, true
   peak ≤ -1 dBTP, captions file (`.srt`).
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
