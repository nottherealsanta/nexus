# 11 — Demo video (3–5 min): a person walks through Nexus

**Status (2026-12-23):** Done. The user approved the film (4:59.7) and it is in the README; the homepage embed and
YouTube wait for the user. [Where the work stands](#where-the-work-stands) is the old handoff, kept for reference.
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
| 4 | Sub agents | The root agent sends out scout/build sub agents; Subagents chip and popover with status and running time; open a sub agent's timeline; **message it** (steer), mention queue/interrupt | 0:35 |
| 5 | Changing the model | Open the model picker mid-session, pick another model, **the cache warning** appears; explain it (the provider caches the conversation prefix, switching re-reads it) | 0:20 |
| 6 | The built-in browser | Open Tidewatch's dev server in a browser tab; the agent drives and checks it; leave a comment on an element; the agent fixes it; reload shows the fix | 0:35 |
| 7 | Terminal | Shell/terminal dock in the desktop app; then the terminal client on the same Nexus Core showing the same sessions; close the app, work keeps going, reopen | 0:25 |
| 8 | The Manager | Talk to the Manager by voice; it starts a session (`via Manager` in that session's timeline) and answers aloud | 0:30 |
| 9 | Auto-archiving | Finished, idle session trees archive themselves after an hour (configurable, `0` disables); Show archived; nothing is lost | 0:15 |
| 10 | What it connects to, and how it runs | Any provider can be connected (Claude Code subscription, Codex subscription, GitHub Copilot and others; do not name Groq), MCP servers, build/orchestrate agents, allow/ask permission with an approval card, the Manager's voice modes | 0:35 |
| 11 | More, quickly | Short beats: worktrees, code mode, `/btw`, phone app | 0:15 |
| 12 | Built with Nexus | Switch to the Nexus project: its sessions and plans; open Nexus web in the built-in browser — Nexus inside Nexus; closing line | 0:22 |

## Decisions (user, 2026-12-22)

- **Example project:** Tidewatch is fine.
- **Script:** approved. Chapter 10 was added afterwards because the user asked to show what Nexus connects to and its
  modes of operation; the user has heard it only in the voice preview.
- **No real model calls: scripted replies under real model names** (replaces "one real run"). Core, tools, file edits,
  tests, browser and clients are real; only the model's replies are scripted. The masking lives in the film pipeline,
  never in the product. The narration makes no claim about a model's speed or quality.
- **No "model replies scripted" line** on the end card or anywhere else in the video.
- **Narrator:** the user, voiced by Caramel-2; the same voice speaks the dictated prompt and the Manager request. The
  male voice was the agent's choice; the user has heard it and did not object.
- **Music:** very soft and subtle, the whole way through.
- **Voice changes from the first preview:**
  - "live duration" was spoken as in "to live". The line is now "open the popover to see their status and how long each
    has been running."
  - Do not mention Groq. ch10-02 is now "Any provider can be connected, including a Claude Code subscription, a Codex
    subscription, GitHub Copilot, and others."
  - Some other lines are not spoken correctly (the user did not say which): record with `--best-of 4`.
- **Browser scene: film the real app window**, not a comment pin drawn in the edit. The user will switch on Screen
  Recording (and Accessibility if needed) when told exactly which app needs it. The Mac's screen may be used. Quit
  Hammerspoon just before filming, because it manages windows, and start it again afterwards.
- **Double-launch bug:** fix it and add it to 0.25 ([13](13-double-launch-fix.md)).
- **Stopped on 2026-12-22**; the user continues later with a new agent.
- **Resumed on 2026-12-22 (second session):**
  - Browser scenes are recorded by the headless 4K recorder: it is the real app, browser and comment pin, with no macOS
    permission. The user saw the proof clip and is happy with it. This replaces "film the real app window".
  - ch07-02 is now "In the desktop app it opens in a split, right below the session." (terminals have no dock).
  - **Show the splash screen and its animation when the app opens** (user): the film opens on the desktop app's launch
    splash (about 1.5 s: mark, flash, curtain) and the voice starts as the curtain reveals the app, so everything shifts
    by about 1.2 s; the splash also plays in chapter 7 when the app is reopened and when the terminal client starts.
    Record these with `preroll_s: 0`; every other clip still trims it.
  - **Voice changes after the round 2 preview** (user): say that the Manager has a wake word, and show it ("Hey Nexus." starts
    the call, no click); the Manager's own built-in voice is heard (its reply to the wake word and its answer); the line on
    its voice being local or live in the cloud moves from chapter 10 to chapter 8; a gap before build and orchestrate;
    pauses at the right moments throughout; **no `/btw`** in chapter 11 or anywhere else.
  - **Better music** (user): lo-fi, chosen from five styles (`music/options/2-lofi-downtempo-full.wav`, now
    `music/bed.wav`). Mix it with `pipeline/audio/fullmix.py` (about 17 dB under speech, up in pauses), not `mix.sh`,
    which buries it.
  - **After the first full cut** (`cut/v1/`, user): the features in chapters 11 and 10 ran together, so each one is its own
    finished sentence with about 1 s of silence and its own on-screen name (narration round 4, 4:57.8). The end card's word
    and logo are set in **OpenMono**, the app's mono font.
  - **State (2026-12-22, night):** all chapters are final; the finished film is `cut/v4/nexus-film-v4.mp4` (4:59.7, 1080p60,
    timeline `pipeline/edit/timeline_v4.json`, built by `build_v4.py`), approved by the user on 2026-12-23. Outputs:
    master, captions and poster in `homepage/video/final/`; web version, captions and GIF in `docs/images/readme/`. Chapter 6 was shot again after a Rune fix found in the
    first cut (`f6bd6c6`: user messages wrap before their label).
  - Found while filming, not fixed: the wake listener can stay off after launch, because its first request can reach Core
    before the client is bound (409), and Rune treats every 409 as "another client holds it" (`nexus-rune/src/wake.rs`).
  - ch04-02 keeps its wording; the app is changed to match: the Subagents popover shows running time in both clients, and
    steering a running sub agent no longer restarts its duration (Core `run_started_at`).

## Where the work stands

Everything is in `~/nexus-film-demo/` (outside the repo, not in git; the folder name must never appear on screen).

| Part | Where | State |
| --- | --- | --- |
| Script | `script.md` | Approved; includes the two changed lines |
| Shot list | `storyboard.md`, `tidewatch-plan.md` | Written before the scripted-replies decision: ignore their "real model" columns, paths and chapter numbers after 9; the on-camera prompts are still right |
| Tidewatch | `tidewatch-src/` (git), `solutions/` | Done and checked: 7 patches apply in order 1, 2, 3, 5, 4, 6, 7 (1-3 in any order), 6 tests pass. Fixed clock in `data/meta.json`; `npm run dev` serves port 5173 |
| Voice and music | `vo/`, `music/bed.wav`, `pipeline/audio/` | First round complete: 48 lines, 4:43.7 with an 8 s gap for the Manager's answer. ch04-02 and ch10-02 are re-recorded and in `timing.json` and `narration-preview.wav`; the user has not heard them and their transcription check is not reported. `preview-with-music.wav` and `report.md` are still the old version. **The full re-record has not started** |
| Edit tool | `pipeline/edit/edit.py`, `README.md` | Done and checked on 4K footage: camera moves with `keep`, dim-everything-else highlights, chapter titles, picture-in-picture, ducked music, `.srt`. About 3 minutes to render per minute of video. Example: `timeline_proof.json` |
| Scripted Core | `pipeline/core/` | Works: `reset.sh`, `start.sh`, `stop.sh`; port 5417, home `/private/tmp/nxf/home`. Replies are JSON files in `example-scripts/`. A guard blocks and logs all outside network traffic |
| Recorder | `pipeline/capture/record.py <plan.json>` | Works: real desktop app, headless, 3840x2160 at 30 fps, drawn pointer, events JSON with element rectangles |
| Chapter 2 | `cap/ch02/ch02.mp4` (28.2 s) | Usable draft; needs one more take (all three sessions work together for only about 4.8 s, and the first 1.5 s is the splash screen). The orchestrator has not reviewed this version |
| Chapter 3 | `cap/ch03/STATUS.md` | Not filmed. The app's speech model is ready and transcribes `dictation.wav` exactly; whether words appear live in the composer is untested |
| Chapters 1, 4-12 | - | Not filmed |

No film, voice or music job was left running, here or on `hamming`, and the scratch Core is stopped. Scratch files in
`/private/tmp/nxf/` can disappear on a restart; `reset.sh` and `pipeline/capture/build-rune-film.sh` recreate them (the
build script has not been test-run).

### What to do next

1. **Voice first, because every clip is timed to it.** Re-record all lines, dictation and Manager request included:
   - Round 1 used `--best-of 3` (`pipeline/audio/gen.py`), so 4 alone changes little. Also use two or more seeds per line
     and strict checks, and ask the user which lines sounded wrong.
   - Lines the transcription doubted: ch02-03 and ch04-01 ("context", "chart"), ch03-02 ("composer"), ch04-03 ("queue"),
     ch05-02 ("read again"), ch06-02 ("Tidewatch"), ch07-03 ("Nexus Core is"), ch09-03 ("archived"), ch10-06 ("allow"),
     ch11-01 ("worktrees", "slash b t w"). "live" in ch03-02 and ch10-07 must rhyme with "five"; that check was started,
     not finished.
   - Keep the current files as `pipeline/audio/round1/`, rebuild `timing.json` and both previews, stay under 4:55, and get
     the user's approval before filming to it.
   Then read `HANDOFF-capture.md` (exact commands and pitfalls), retake chapter 2 and film chapter 3.
2. Film 4 and 5 in the same chart session. Chapter 4: click the Subagents chip, open the build sub agent, type the steer
   "Keep the y-axis in metres and label it clearly." and send it **through the app**. Chapter 5: open the picker with the
   pointer, choose the newest Claude Sonnet, hold on the cache warning for 5 s, click Switch.
3. Film 1, 7, 9, 10, 11 and 12 with the headless recorder where it can, then 8 with a scripted Manager (`docs/manager.md`,
   "Driving a scripted Manager") that answers in Nexus's built-in voice.
4. Film the browser parts (6 and the end of 12) in the real window, see below.
5. Edit, then rounds 4 and 5 under [Do](#do). Show the user a first cut before replacing anything in the README.

### The browser scene (solved: see Decisions, "Resumed")

The headless recorder does show the live browser and the real comment pin at 4K: give the scratch Core
`NEXUS_BROWSER_ENGINE` and run the app with `RUNE_CPU_FIRST=off`. Proof: `cap/browser-proof/`. The rig includes it, and runs
several scratch copies at once (`NXF_ROOT`, `NXF_CORE_PORT`, `NXF_WEB_PORT`; see `HANDOFF-capture.md`). No macOS permission
is needed.

### Pitfalls found

- On-screen story: older sessions in the sidebar must not already contain the work being asked for; every session needs a
  proper title; all three sessions must be seen working at the same time.
- Show current models (GPT-6.3 Astra in the draft), not GPT-5.4, which the first test clip used.
- The pointer must make every click it appears to make, dialogs included.
- Chapter 3 uses a scratch build of the desktop app whose only change is that `NEXUS_FILM_DICTATION_WAV` replaces the
  microphone with `vo/dictation.wav`; speech to text is the app's own. Never build it into the repo.
- Zooming on the timeline above about 1.8x cuts lines at the edges; give the camera a `keep` rectangle.
- Caramel garbles a line that starts with an em dash clause, and more than three jobs at once lock up `hamming`.
- Check agents' work on disk: one agent twice returned an old report instead of its result, and the `opendesign` provider
  dropped the connection several times.
- Until Core is restarted with the [13](13-double-launch-fix.md) fix, never start several sub agents in the same step as
  another tool call: each may be launched twice.

## Do

1. **Round 1 — script + storyboard:** done.
2. **Round 2 — build:** done (Tidewatch, scripted Core and recorder, voice and music, edit tools).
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
