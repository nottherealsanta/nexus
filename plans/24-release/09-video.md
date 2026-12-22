# 09 — New promo video (~1:30), from scratch

**Moved to 0.25 (2026-12-22):** the user replaced the promo with a 3–5 min narrated demo video,
[25-release/11-demo-video.md](../25-release/11-demo-video.md). The promo cut below is not published; the README keeps
showing it until the demo replaces it. The "Tools" section still applies to the demo.

**After:** 06 (features final), ideally 07. Parallel with 08.

User decision 2026-12-20: nothing of the old homepage video is kept (deleted from `homepage/video/`); redo it. The
earlier v2 attempt in `~/nexus-film-v2` (script, VO round 1) is left on disk; ask the user whether to reuse its
script before starting — default: start fresh.

## Tools (still valid)

- Wording: never say "Rune" (say terminal, desktop app, web app, phone app); Nexus runs on your own machine. Do not
  reuse the old video's script/structure.
- Cinetic Studio: `~/tools/cinetic` (+ `.venv`), Python per-frame Skia/NumPy via `stage.render`; local render. Test:
  `~/tools/cinetic-test/`.
- Voice: Caramel-2 on **hamming** only (this Mac is low on disk): `~/tools/caramel-remote.sh <voice> <tone> <out.wav>
  "<text>" [--seed N --best-of N]`; voices `caramel-2-female|male`; tones normal|thinking|happy|excited|serious|shout;
  pauses `<p:200|500|900>`. Weights `/Volumes/minsky/model-weights/caramel-2`.
- Music: ACE Music V1 Flash CLI `/Applications/ACE Music.app/Contents/MacOS/acemusic` (`acemusic service start`; may
  run here). CC0 fallback via Cinetic `sound.py`.
- "One more thing" Manager segment: real Core + real model in a scratch `NEXUS10_HOME` (never `~/.nexus`); user lines
  via `POST /api/manager/say` voiced by Caramel female; the Manager's answers use Nexus's own built-in text-to-speech
  from that real run, not Caramel (user, 2026-12-21); the Manager really runs `start_session`, first message shows
  `via Manager`. On-screen text only (not narrated): GPT live/realtime, local full-duplex model and cascade mode
  are supported.

## Do

The video is about Nexus in general, what it is and why you would use it, not a tour of the 0.24 release (user,
2026-12-21): release features may appear on screen but are not headline scenes. Work dir outside the repo:
`~/nexus-film-v3` (`script.md`, `storyboard.md`, `plan.md`, `frames/`).

Round 1 (script + storyboard) approved 2026-12-21: 8 scenes, ~1:30 — problem → what Nexus is → orchestrator / build
agents / sub agents / forks → built-in code mode → built-in browser on the demo project's own docs page (not the
pricing demo) → desktop, terminal and phone on Nexus Core, work keeps going when apps close → montage (speech to
text, recorder, usage, providers, terminal, projects, worktrees; no "code kernels", scene 4 covers it) → "one more
thing": the Manager. Say "Nexus Core", never "server". Scene 8 is recorded in cascade mode so the Manager speaks with
Nexus's built-in TTS (it is scripted, so cascade's model is fine; user).

User decision 2026-12-21 (overnight): finish rounds 2–4 without waiting for review; make it interesting and
attention-grabbing. Outputs: a high-quality master (~100 MB) on disk only in `homepage/video/final/` (gitignored,
not in git); a small web version (a few MB) committed for the GitHub README so it shows on the repo home page; the
quality should be good enough for the homepage. No deploy. Clean up scratch files and worktrees when done.

## Status (2026-12-22, overnight)

Final cut v2, 1:39: `homepage/video/final/nexus-promo-master.mp4` (98 MB, gitignored) and
`~/nexus-film-v3/final/` (`nexus-promo-web.mp4` 5.3 MB, `preview.gif`, `poster.png`, `contact-sheet-v2.png`; the master
lives only in `homepage/video/final/`). Scratch dirs and the v1 rough cut were deleted.
The README shows `docs/images/readme/video-preview.gif` linking to `docs/images/readme/nexus-promo.mp4` (GitHub
strips `<video>` for repo files; an inline player needs a `user-attachments` upload through github.com).

- Narration: Caramel-2 male (`vo/s01–s08.wav`); user lines Caramel-2 female; music ACE (seed 512), -16 LUFS, true
  peak -3.7 dBTP; lift at 1:10 on "And one more thing".
- Footage: real headless desktop-app recordings against scratch Nexus Cores (`/private/tmp/film3`, deleted after).
  Scene 8 is a real Manager run (cascade, `codex/gpt-6.1-terra`, real `start_session`, `via Manager`, built-in Phonon
  TTS). Composited: scene 5 comment pin (headless browser pane has no live comment layer), scene 6 close/reopen
  beat and terminal still, scene 7 tiles.
- Checks: OCR of every second found no scratch paths, no context dump, no "Rune".
- Open for the user: review the cut (nits: some scene 8 zooms crop text mid-line; the terminal in the three-apps shot
  is small); publish (YouTube/R2) and swap the homepage embed; optionally an inline README player via a
  `user-attachments` upload. Re-edit: edit pipeline `edit.py`/`mix.sh` was in `/private/tmp/film3/scripts`, copied
  to `~/nexus-film-v3/pipeline/`. Those scripts still point at the deleted `/private/tmp/film3` scratch (Nexus Core
  home, fake HOME, intermediate renders): a re-edit means re-seeding (`seed_extra.py`) and re-capturing, or pointing
  the paths at `~/nexus-film-v3/cap/`, which holds the captured clips.

## Done when

The README on GitHub shows the video (done); the master is in `homepage/video/final/` (done); the user approves the
final cut; `homepage/index.html` embed updated only when the user publishes it.
