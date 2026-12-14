# Nexus homepage and demo video

This folder holds two things:

1. **The website** for https://nexus.santa.build: static files (`index.html`, `style.css`, `page.js`, `fonts/`,
   `assets/`, `icons/`, `mark.svg`). No build step.
2. **The demo video** (`video/`): a screen-share film of the Nexus clients (terminal, desktop app, web app, phone
   app) with music and voiceover, made entirely on this machine. **New target: ~1:30, 1920×1080, 60 fps.**

A new agent picks up from here. Read the whole file. **[Next version: user direction](#next-version-user-direction)**
is the work to do; everything above it is the current state. The per-stage docs it points to have the commands.

---

## 1. The website

| What | Where |
|---|---|
| Redesign (minimal, Rune-like, video centrepiece) | **branch `homepage-redesign`**, worktree `/Users/santa/repos/nexus-homepage` (HEAD `a1b6b1ed`). **Not merged to `main` yet**: `main`'s `homepage/` is still the old design. Merge it before deploying again. |
| Design tokens | Rune dark theme from `interface/theme.toml`: canvas `#0B0B0B`, panel `#1e1e1e`, raised `#242424`, text `#ffffff`, muted `#868c93`, accent `#e8a46e`, success `#8fc46a`. Fonts Allo + **OpenMono** (OFL, in `fonts/` on the branch). |
| Wording rules (user) | Never say "Rune" on the site or in the video; say terminal (TUI), desktop app, web app, phone app. Nexus runs **on your own machine** as a server: clients connect to it and it keeps running when they close. Never imply it's a cloud/remote service. |
| Video element | `<video id="demo">` in `index.html`; `src` placeholder `https://media.santa.build/nexus/nexus-demo-1080p60.mp4`, poster `assets/demo-poster.jpg` (temporary). Also add a VP9/WebM `<source>`: some Chromium builds (Helium, the Nexus browser) cannot play H.264. |

### Hosting (set up 2026-12-14; the user said **no deploys for now**)

- Site: container (Caddy, read-only) on the `app` VM at `127.0.0.1:8093`, behind Cloudflare tunnel `app`, proxied
  CNAME `nexus`. Built by hand (no deploy-on-push). Recorded in `../santa.build` commit `ffaf2e2` (**not pushed**).
- Video storage: R2 bucket `nexus-media`, public domain `media.santa.build`, CORS GET/HEAD + Range from
  `https://nexus.santa.build`. The `cf` CLI is on `build-box` (`ssh root@build-box`, `export PATH=/opt/node/bin:$PATH`).
  `cf r2 objects put` caps uploads at 300 MB, no cache-control option. A test object `nexus/test.txt` is still there.
- `scripts/deploy.sh [site-dir]` builds/starts the site container; `scripts/upload-media.sh <file> [key]` puts a file in R2.
- Rollback: on `app`, copy `/srv/apps/nexus/.env.prev` to `.env`, then `docker compose up -d`.

---

## 2. The demo video: pipeline (current state, v7 final)

```mermaid
flowchart LR
  S[SCRIPT.md] --> V[voice: Libra TTS per line]
  S --> F[footage: real clients, scripted model, 4K]
  M[music: ACE] --> X[mix: place lines + flat music bed]
  V --> X
  V --> T[slots.json]
  T --> A[author.py -> timeline.json]
  F --> A
  A --> R[C++ renderer]
  R --> O[picture]
  X --> Z[mux: mp4 + webm]
  O --> Z
```

All work is on `main` in `/Users/santa/repos/nexus` (not the homepage worktree). Commit only your own paths
(`git commit -- homepage/video/...`); **never `git add -A`** and **never `git pull --rebase`** in this repo (local
history has merges; a rebase tries to replay many commits and conflicts). Publish with `git push origin main`; if
rejected, `git pull --no-rebase`. Everything big is gitignored (`*.wav`, `*.mp4`, `renders/`, `footage/clips/`,
`footage/work/`, `film/chunks/`, `film/stills/`, `cpp-3d-styles/`, venvs).

| Stage | Where | Current state |
|---|---|---|
| Script | `video/SCRIPT.md` | **v3.2** (27fc28c7; 1.3× voice, splash opening, "your machine" wording, 04b "Builders work in parallel", scene 4 child-timeline story, scene 5 cheap forks, scene 8 `/learn` + "No restart.", 06d/06e cut, no 09f). VO lines are machine-readable: `- <id> \| <pause before s> \| <text>`, one TTS file per line. The v7d cut extends the outro so the film ends 3.0 s after 10d (89.36 s with the music's real ending fade). Shots table at the bottom. |
| Footage | `video/footage/` — **[footage/README.md](video/footage/README.md)** | 33 clips in `footage/clips/`, **3840×2160 60 fps h264** (Rune `--size 1920x1080 --scale 2`; TUI xterm.js DOM renderer, DPR 2, font 16, 198×56 cells); phone `02_phone` 1290×2796. **v3 re-record (ea7591dc)**: `00_splash_rune` (3.6 s, final TUI-matched splash: flash 2.52 s, curtain 2.68–3.13 s, revealed Rune UI held to 4.0 s), `04_rune`/`04_tui` (parent timeline → click child → child timeline, no sidebar), dark `06_browser_rune` (yearly toggle), `06_comment_rune`, `06_page_comment`, `08_skills_rune`/`08_skills_tui` (`/learn`). The splash clip is a parameter and scene 0 has its own chunk. Old versions in `clips/v1/`, `clips/v2_720/`, `clips/v3_old/`; v3 stills `footage/work/stills_v5/`. |
| Voice | `video/audio/scripts/vo_lines.py` | Libra TTS (`Ekam/Libra-TTS`, venv `video/.venv-tts`), **jon cheerful profile `jon_cheerful_v30` at 1.3× speed**, unchanged lines reuse v2.3 recordings. Files in `audio/vo/jon_cheerful_v30/<id>.wav`, `durations.json`, `slots_v7.json`/`slots_v7b.json`/`slots_v7c.json`/`slots_v7d.json`; ASR-checked (`asr_v7*.json`). Landed in c0cfbb2e (v7b trim 88c70f23, v7c 27fc28c7, v7d outro tail 0f4a5d4b). |
| Music | `video/audio/scripts/music7.sh`, `music_info.py` | ACE Music, 4 candidates in `audio/music/v7/`. Chosen **`01_outrun_seed73.wav`** (seed 73, 130.0 BPM) for matching track 3's BPM/RMS and clean fade/ending; its drop at 76.73 s maps onto the scene 9 slot start (69.29 s). 90 s, flat bed at −14 dB, fade-in 0.5 s / fade-out 2 s. Landed in c0cfbb2e; v7d uses the track's real ending fade. |
| Mix | `video/audio/scripts/mix_v7.py` | **`audio/mix/v7d_jon_cheerful_outrun.wav`** (89.36 s, v7d 0f4a5d4b): same VO placement as v7c, 1.3× VO at slot start + script pauses, no music-window rises, drop on scene 9, ~3 s music tail after 10d, −15 LUFS / TP −1.5. `beats_v7d_outrun.json` = beat/bar grid, `report_v7d.json`; earlier v7/v7b/v7c mixes kept. |
| Picture | `video/film/` — **[film/README.md](video/film/README.md)** | C++ ray tracer (the user chose the "Code to Video (C++)" skill, https://github.com/petergpt/cpp-3d-styles cloned to `video/cpp-3d-styles/`; **not HyperFrames**). **v7 look (c7effede) + feedback passes efd46ca3 / 07703c7a / eb453282**: OpenMono everywhere (`film/fonts/` + OFL), white/black neutral palettes + `monoAccent` orange suppression, kinetic OpenMono captions (no pill; `typed`/`reveal` selectable), **no scene-title words**, focus cameras use `safeBottom: 0.85` so UI stays above the bottom ~15% caption band (closer angled 3D shots per line), screens have only a very dark subtle edge (no white rim), flat scene-0 TUI-matched splash held to the cut (no fade to black), scene 1 opens on a pixel-identical flat frame and cross-dissolves into the 3D screen with matched full-frame → angled camera (no second logo beat), scene 2 hard cuts desktop ↔ terminal and ends with a composed server-node + full portrait phone shot (3D-angled, 02f caption), scene 9 montage, scene 10 outro: 10a node/clients diagram + caption, 10b logo assembles from particles at 1/3 width with left-to-right group sweep + OpenMono “nexus” wordmark, 10c normal caption, 10d `"Or let it."` typed composer caption with blinking cursor at the bottom band replacing 10c, hold through the 3 s tail, final logo flash ~1 s before end, gentle 0.55 s fade to black; no ambient dots in the outro. Exact 5-row OpenMono `_/` glyph block from `nexus-tui/src/paint.rs::LOGO` (26 cells / 13 groups). `profile.json` reads v30 `slots_v7d` + `beats_v7d_outrun`; re-run `author.py` to regenerate `timeline.json`. |
| Preview | `video/renders/preview/v7d_507_preview.mp4` + `video/renders/preview/sheets_v7d/` | **540p30, 89.36 s, style 507, v7d mix — reviewed and approved.** 1 fps contact sheets `sheet_01..03.png`, first-8 s / outro 4 fps strips, full-film 4 fps scan, scene-2 17–24 s 4 fps strip and 8 fps transition strip; 1080p stills in `film/stills/v7d_1080` (no orange, readable, no "Rune"). |
| Master | `video/renders/master_507.mp4` + `video/film/chunks/507/` | **1080p60 h264 High CRF 16, 5362 frames / 89.36 s, style 507**, rendered split across this Mac and `hamming` (local `s00 s01 s02 s04 s06`, hamming `s03 s05 s07 s08 s09 s10`), per-scene chunks `s00`–`s10`. A splash swap re-renders `s00` only (`rm chunks/507/s00.mp4; scripts/master.sh 507 s00; scripts/master.sh 507 concat; audio/scripts/mux.sh`). |
| Mux / final | `audio/scripts/mux.sh`, `video/renders/final/` | **`nexus-demo-1080p60.mp4`** (h264 copy + AAC 256k, faststart) and **`nexus-demo-1080p60.webm`** (VP9 + Opus), cut to the 89.36 s v7d mix. `audio/scripts/mux.sh [style] [mix.wav]` defaults to style 507 + `audio/mix/v7d_jon_cheerful_outrun.wav`. |

Renderer notes: build `clang++ -std=c++20 -O3 -ffp-contract=fast -fno-math-errno src/render.cpp -o render`;
stills `scripts/still.sh <style> <scene> <local s> <out.png> [spp]`; preview `scripts/preview_full.sh` (defaults to the v7d mix);
masters `scripts/master.sh` (resumable per-scene chunks); splash swap = re-render `chunks/507/s00.mp4` ->
`master.sh 507 concat` -> `audio/scripts/mux.sh`. ~0.25 s/frame at 1080p 10 spp; renders were split across this Mac
and `hamming` (`ssh hamming`, M4 16 GB, `~/nexus-film/`). Timeline objects `screen`, `text`, `node`, `line`, `logo`,
`flat`, `ambient` (only drawn when explicitly present); camera keys world `{eye, look, width}` or focus
`{focus, uv, srcw, yaw, pitch, dist}` (`srcw` in source px); scene `fadeOut` fades the final frame after captions;
logo `anim` supports a second flash (`flash2`/`flash2Dur`) and `flash: -1` disables the first.
Orange check helper `film/scripts/check_orange.py`. The skill demands an independent review by "GPT-6.3-Astra with
the Video Tool plugin": not available here, so say it's missing.

Footage = real Core (scratch `NEXUS10_HOME` + scratch `HOME`, never `~/.nexus`), real tools, scripted model shown as
**`deepseek-v4.1-flash-1214` · provider `opencode`** (user decision), workspace `~/code/shop-api`. Settings →
Providers calls that provider "OpenCode Go" (real client naming).

Machine: memory budget ≤ 16 GB on this Mac; `hamming` is free. ACE: `acemusic service start` /
`acemusic run "<desc>" --duration N --seed S -o out.wav --format wav --json -q` / `service stop`; don't run while a
kinnam Ideogram worker runs.

### Related client work done in this round (landed, pinned in Prime)

- Rune automation approval card is a readable summary (nexus-rune `d4f83ba`, nexus-tui `b04aa08`, Prime `4999ad37`).
- Rune footer branch refreshes on `session.directory_changed` (nexus-rune `4ad801c`).
- Rune Settings redesigned as a full-window page with real controls (nexus-rune `68b3aae`, Prime `0e62c1db`).
  Open: at 1080p the page leaves a lot of empty space (narrow column, blank lower half) — ask the user if they want
  it wider. MCP-detail and agent/model picker dialogs keep the old dialog chrome.
- Pre-existing, not fixed: 5 failing Rune headless tests (`ask_child_is_visible…`, `composer_picker_hover…`,
  `dictation_field_silence…`, `manager_pipeline_dictation…`, `the_busy_light_composer…`); `check_manifest.py` flags
  `strings.recorder.recent.title` unused. Prime's `nexus-rune` checkout has an **uncommitted `src/compose.rs` edit
  that no agent of this round made** (Enter runs a slash command directly) — leave it alone, ask the user.
- Fish Audio drama weights (`kinnam/weights/fish-audio-drama-3-4bit`) are now fully downloaded; not used (user chose Libra).

---

## Next version: user direction (implemented in v7)

The user watched `renders/preview/v3_507_preview.mp4` and asked for all of the following. **Status: implemented in
v7 / v7d** — audio/script c0cfbb2e, 88c70f23, 27fc28c7, 0f4a5d4b; footage ea7591dc; film look and feedback passes
efd46ca3, 07703c7a, eb453282. The reference photo inspiration was never provided, so we proceeded without it.
Rules still apply: no "Rune" on screen; it runs on your machine; text on screen must be readable.
**Deploy/upload NOT done** (user said no deploys).

Done / choices:
- **Length/voice/music**: 89.36 s cut + 1.3× voice in `jon_cheerful_v30` (`slots_v7d` + 3 s music tail), 130 BPM
  outrun track `01_outrun_seed73` chosen for BPM/RMS match and drop on scene 9 — rationale in c0cfbb2e,
  0f4a5d4b and `audio/mix/report_v7*.json`.
- **Look**: OpenMono everywhere; white/black neutral palettes and orange suppression; kinetic captions (chosen
  over typed/reveal: reads immediately, completes in short montage captions, still animated); angled 3D camera
  (farther, parallax); dark browser/pricing page; splash recording + flat scene-0; mark + OpenMono "nexus" outro.
- **Script/scenes**: wording/script changes are in `SCRIPT.md` v3.2 (c0cfbb2e → 88c70f23 → 27fc28c7); v3
  re-recorded footage (ea7591dc) is in-pointed in `author.py` for scenes 4, 6, 8; splash `00_splash_rune` is the
  final TUI-matched recording (clip is parameterized, scene 0 has its own chunk).
- **Super-resolution**: Upscayl/ncnn tested on 4K still; not adopted (no clear text gain; native 4K is crisp).
- **Final user feedback passes (v7b/v7c/v7d, efd46ca3 / 07703c7a / eb453282)**: 06d/06e cut, 08b trimmed
  ("No restart."), 04b wording ("Builders work in parallel"), scene-title words removed, safe bottom ~15%
  caption band / UI kept above scrim, closer angled 3D camera per line, white window rim removed, exact 5-row
  logo (row 4 fixed), splash handoff with no second logo beat and no dark gap, scene 2 screen-to-screen cuts and
  full-phone composed shot, new outro (10a diagram, 10b particle logo + group sweep + wordmark, 10c caption,
  10d typed "Or let it." composer line with blinking cursor below the logo, 3 s hold, final flash, gentle fade
  to black). Preview approved; **1080p60 master, concat, mux (MP4 + WebM) and final frame checks done**.
- **Outstanding / not done**: reference photo inspiration (never supplied; proceeded without). Deploy/upload
  not done (user said no deploys). Splash is the final TUI-matched clip (future redesign remains a one-chunk swap).

### Length, voice, music
- **Make it short: ~1.5 min (90 s).** — done: 92.16 s → 89.36 s final (v7d tail).
- **DONE** — **Voice at 1.3× speed** (same jon cheerful voice). Do it with a clean time-stretch of the rendered lines (no pitch
  change; ffmpeg `atempo=1.3` or better), or Libra `pace="fast"` if that sounds better — compare and check ASR.
- **DONE** — **New music, same vibe as the outrun track (track 3), 90 s long.** Generate with ACE (start from the track 3 prompt
  and seed 73 in `audio/scripts/music3.sh`, `--duration 90`), a few candidates, let the user pick. Keep the flat bed
  (no volume rises), place the drop on a key cut.

### Look
- **DONE** — **Font: OpenMono everywhere** — captions, the logo wordmark, any text in the film (OFL, in the homepage worktree
  `fonts/`). **Logo should be in this font.**
- **DONE** — **No orange theme: just white and black.** Remove the orange accent from captions, logo, underline, highlights.
- **NOT DONE (photo not provided)** — **"Take inspiration from this photo, or the aesthetics of the video."** The
  reference photo was never provided; proceeded without it (ask the user if they still want a pass).
- **DONE** — **Captions: OpenMono, no background pill**, and find more interesting ways to show them (kinetic type, reveals,
  typed-out text, placement tied to the UI — your proposal; show the user options).
- **DONE** — **Camera: fewer flat extreme close-ups.** Shots can be farther away and in 3D — "a close-up 3D way" (angled
  screens in space, depth, parallax) rather than flat crops. To keep text crisp when moving close, the user suggests
  **finding the best local super-resolution model** (search for it; must run on this Mac/hamming) and upscaling the
  frames/clips used in close-ups.
- **DONE** — **The real browser must be in dark mode** — the pricing page in scene 6 is the only light part of the film. Make
  the demo page (and browser chrome if shown) dark; re-record the 06 clips.

### Script / scenes
- **DONE** — Wording: **"your laptop" → "your machine"** (VO, captions, everywhere).
- **DONE** — **Sub agents (scene 4):** don't say "delegates" and then explain — remove that line and just show it. Instead of
  the right sidebar, show **the context timeline, then click on the sub agent and look at the sub agent's own
  timeline**. Remove "Finally, a colleague who reads the whole thread." (Needs a footage re-record: Rune clip that
  clicks into a child session.)
- **DONE** — **Forking (scene 5):** say it simply: if the agent decides there are many paths, it can fork itself, and the forks
  share the prompt cache, so it's cheap. Something like that.
- **DONE** — **Skills (scene 8):** just show the **`/learn` command**, and say it can be used at any point in the session.
  (Needs a footage re-record showing `/learn`.)
- **DONE** — **Remove "Even the bad ideas."** (scene 9).
- **DONE** — **Outro (scene 10):** remove `nexus.santa.build`; remove the install script. Just the logo on top and the word
  **"nexus"** in OpenMono below it.

### Suggested order
1. Get the photo from the user. Rewrite `SCRIPT.md` for ~90 s with the changes above; show the user the new lines.
2. In parallel: music candidates (90 s); super-resolution model search + test on one 4K still; footage re-records
   (dark browser page, scene 4 child-timeline click-through, scene 8 `/learn`).
3. Voice: re-render changed lines, apply 1.3×, recompute slots (`vo_lines.py`, new profile/slots file).
4. Film: OpenMono, black-and-white, new caption treatment, 3D camera language, new outro; `profile.json` → new
   slots/beats; stills check at 1080p; 540p preview for the user.
5. **DONE** — masters (style 507), mix, mux (MP4 + WebM), final-frame checks. **NOT DONE** — merge
   `homepage-redesign` / deploy / upload (`media.santa.build`), because the user said no deploys.
