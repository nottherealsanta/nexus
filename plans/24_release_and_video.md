# 24 — Design passes, release 0.24.0, new demo video

User request (2026-12-20, voice): two design passes so Rune and the TUI are top quality and everything works →
merge and commit all worktrees, delete them, clean up → release **0.24.0** → a new ~1:30 promo video. Keep this
file updated as steps land.

## Status (updated 2026-12-20, all work STOPPED by the user; nothing running)

Resume order: finish step 3 (confirm `scripts/nexus check` passes) → step 5 release → step 6 video.

| Step | State |
| --- | --- |
| 1. Design pass 1 (audit + 6 fixes + test repair) | **Done**: Prime `3ee4b7a8` (tui `37e11c2`, rune `7c02d4e`, interface `8d7032d`); both client suites green with `--no-fail-fast` |
| 2. Design pass 2 (re-audit + fixes A/B/C) | **Done and pinned** (Prime `0bc7ba39`, `9e233148`): B tui `4b1823a`; C interface `878f353`, tui `ec8bb40`, rune `0b1a218` (palettes 233/233, light row `#deded9`, image results under collapsed groups); A rune `38e6511` (tabs, usage, voice verbs, terminal dock) |
| 2b. Phone voice (user decision below) | **Stopped by user** ("I will test it on my side"). Work kept on branches, not on main: nexus-rune `phonevoice` (`5623871`, PWA composer dictation + Manager voice) and `ios-voice-rune` (`1c5520a`, iOS native audio); Prime `scripts/nexus` Info.plist mic text in `/tmp/ios-voice-scripts-nexus.patch`. Already on main before the stop: nexus-voice `200d0e5` (iOS audio support; Prime deliberately pins nexus-voice at `1faf106` to match the clients' Cargo revs, `3160a3c0`), Prime docs `63821bce` (mobile scope says phone dictation/Manager voice — code only on the branches). Do not resume unless the user asks |
| 3. Core tests / `nexus check` | Core tests + ruff fixed (`ff6cd31d`, `976817b9`). TUI Rust 1.100 clippy + rustfmt fixed (tui `f8083da`); Rune scheduled/event-stream test flakes fixed (rune `aa05571`, `71caa66`); all pins bumped. "Green check" builder was stopped mid-run: **a full `scripts/nexus check` pass is not yet confirmed** — rerun it first, on an otherwise idle machine (under heavy load Core's `loop-blocked` teardown instrumentation intermittently fails passing Core tests). Markdown-link fix `744b381d` is in |
| 4. Worktrees merged + deleted | **Done** for all Prime and component worktrees (all were merged). Core now allows deleting worktrees used only by archived sessions (`7e961640`). Unmerged branch kept: `lfm-livekit-turn` (opt-in LiveKit turn detector experiment, no worktree). Leftover scratch dirs `/Users/santa/repos/wt/{p90-shots,p90-tasks,rune-pv-check,splash-captures}` (not worktrees) can be deleted |
| 5. Release 0.24.0 | Not started |
| 6. Video | Toolchain ready, script + VO round 1 done; capture/music/render after the release |
| 7. Old video removed | **Done** `5656f0ec` (kept code + `homepage/video/final/nexus-demo-1080p60.mp4`) |

## User decisions

- Phone gets live dictation and Manager voice; **models never run on the phone** — all audio is routed to the Core
  machine, in and out (2026-12-20). Update plans/05 mobile scope + porting ledger (phone-voice builder owns this).
- Worktrees of archived sessions may be deleted; agent may delete them itself.
- Old video: delete everything except its code and the final video (done).
- Video voice = **Caramel-2**, run on **hamming** only (this Mac is low on disk). ACE Music may run here.

## Design passes

- Audit captures: pass 1 `/tmp/audit-out/{tui,rune}/`, pass 2 `/tmp/audit2-out/`. Capture commands:
  `/tmp/DESIGN-PASS-1.md` (seed scripted Core, TUI `--dump-frame` + headless Chrome, Rune `--snap`). Tips: put
  `NEXUS10_HOME` under `/private/tmp` (recorder 503 toast otherwise); delete `$HOME/rune-layouts.json` per Rune shot.
- Pass 2 open items: A = Rune tab sizing, usage Window column, voice button verbs, terminal dock labels; C = light
  `interactive.row_selected = #deded9` (fallback256 252), palette count reconciliation (TUI 197 vs Rune 224, add
  per-client count tests), keep image tool results visible below collapsed groups (both clients).
- After pass 2: one integration check (pins, `nexus components status`, both suites, `nexus check` incl. TUI clippy).

## Release 0.24.0

release-please (`release-please-config.json`, manifest `.release-please-manifest.json` = 0.22.1, workflow
`.github/workflows/release.yml`). Last tag `v0.22.1`. Skip to 0.24.0 with a `Release-As: 0.24.0` commit footer, merge
the release PR, check the GitHub release assets (`install.sh`, wheel, TUI binaries, SHA256SUMS) and that CHANGELOG's
Unreleased notes moved under 0.24.0. Restart Core afterwards.

## Video

- Working dir: `/Users/santa/nexus-film-v2/` — `SCRIPT.md` (storyboard, 126 BPM, 90 s; shot list; VO table; ACE
  music brief; uncertainties), `audio/vo/r1/` (VO round 1, 2 takes/line, picks in SCRIPT.md + manifest.json).
- Wording rules: never say "Rune" (say terminal, desktop app, web app, phone app); Nexus runs on your own machine.
  Do not reuse the old video's script/structure.
- Cinetic Studio: `~/tools/cinetic` (+ `.venv`), Python per-frame Skia/NumPy via `stage.render`; local render, no
  sign-in. Test: `~/tools/cinetic-test/`.
- Caramel-2 on hamming: `~/tools/caramel-2` (venv), weights `/Volumes/minsky/model-weights/caramel-2`. From here:
  `~/tools/caramel-remote.sh <voice> <tone> <out.wav> "<text>" [--seed N --best-of N]`. Voices
  `caramel-2-female|male`; tones normal|thinking|happy|excited|serious|shout; pauses `<p:200|500|900>`.
- Music: ACE Music V1 Flash CLI `/Applications/ACE Music.app/Contents/MacOS/acemusic` (`acemusic service start`;
  community licence) — EDM bed per the brief in SCRIPT.md. CC0 fallback via Cinetic `sound.py`.
- "One more thing" Manager segment: real Core + real model in a scratch `NEXUS10_HOME` (never `~/.nexus`), user lines
  via `POST /api/manager/say` voiced by Caramel female, Manager answers re-voiced by Caramel male from the real
  `manager.speech` text; Manager really runs `start_session`, first message shows `via Manager`.
- Plan: 4 rounds (capture → rough cut → review → refine). Final into `homepage/video/final/`; no deploy (user said no
  deploys for now).
