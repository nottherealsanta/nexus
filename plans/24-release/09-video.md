# 09 — New promo video (~1:30), from scratch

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

Four rounds, each reviewed by the user: script + storyboard → capture + rough cut → review → refine and final mix.
The video is about Nexus in general, what it is and why you would use it, not a tour of the 0.24 release (user,
2026-12-21): release features may appear on screen but are not headline scenes. Work dir outside the repo
(e.g. `~/nexus-film-v3`); final render into `homepage/video/final/` (gitignored) and published by the user. No deploy.

## Done when

The user approves the final cut; 08's README links it; `homepage/index.html` embed updated only when the user
publishes it.
