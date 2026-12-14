# Nexus homepage and demo video

This folder holds two things:

1. **The website** for https://nexus.santa.build: static files (`index.html`, `style.css`, `page.js`, `fonts/`,
   `assets/`, `icons/`, `mark.svg`). No build step.
2. **The demo video** (`video/`): a ≤ 2:30, 1920×1080, 60 fps screen-share film of the Nexus clients (terminal,
   desktop app, web app, phone app), with music and voiceover, made entirely on this machine.

A new agent picks up from here. Read the whole file: **[Status and next steps](#status-and-next-steps)** says what
the user wants changed. The per-stage docs it points to have the commands.

---

## 1. The website

| What | Where |
|---|---|
| Redesign (minimal, Rune-like, video centrepiece; Rune mockup removed) | **branch `homepage-redesign`**, worktree `/Users/santa/repos/nexus-homepage` (HEAD `a1b6b1ed`). **Not merged to `main` yet**: `main`'s `homepage/` is still the old design. Merge it before deploying again. |
| Design tokens | Rune dark theme from `interface/theme.toml`: canvas `#0B0B0B`, panel `#1e1e1e`, raised `#242424`, text `#ffffff`, muted `#868c93`, accent `#e8a46e`, success `#8fc46a`. Fonts Allo + OpenMono (OFL, copied into `fonts/`). |
| Wording rules (user) | Never say "Rune" on the site or in the video; say terminal (TUI), desktop app, web app, phone app. Nexus runs **on your own laptop** as a server: clients connect to it and it keeps running when they close. Never imply it's a cloud/remote service. |
| Video element | `<video id="demo">` in `index.html`; its `src` is a placeholder `https://media.santa.build/nexus/nexus-demo-1080p60.mp4`, poster `assets/demo-poster.jpg` (temporary). Also add a VP9/WebM `<source>`: some Chromium builds (Helium, the Nexus browser) cannot play H.264. |

### Hosting (already set up 2026-12-14; the user said **no deploys for now**)

- Site: container (Caddy, read-only) on the `app` VM at `127.0.0.1:8093`, behind Cloudflare tunnel `app`, proxied
  CNAME `nexus`. Built by hand like `alphatoezero` (no deploy-on-push). Recorded in `../santa.build` commit `ffaf2e2`
  (AGENTS.md current state + log, `subdomains.json`, new `nexus/` build context; **not pushed**).
- Video storage: R2 bucket `nexus-media`, public custom domain `media.santa.build`, CORS for GET/HEAD + Range from
  `https://nexus.santa.build`. The `cf` CLI lives on `build-box` (`ssh root@build-box`, `export PATH=/opt/node/bin:$PATH`).
  `cf r2 objects put` caps uploads at 300 MB and has no cache-control option. A test object `nexus/test.txt` is still there.
- `scripts/deploy.sh [site-dir]`: builds and starts the site container on `app` (pass the worktree's `homepage` until merged).
- `scripts/upload-media.sh <file> [key]`: copies a file to build-box and puts it in R2 (key defaults to `nexus/<name>`).
- Rollback: on `app`, copy `/srv/apps/nexus/.env.prev` to `.env`, then `docker compose up -d`.

---

## 2. The demo video: pipeline

```mermaid
flowchart LR
  S[SCRIPT.md] --> V[voice: TTS per scene]
  S --> F[footage: real clients, scripted model]
  M[music: ACE] --> X[mix: sync + duck + loudnorm]
  V --> X
  F --> R[film: C++ renderer, timeline.json]
  R --> O[master mp4, no audio]
  X --> Z[mux: final mp4 + webm]
  O --> Z
```

| Stage | Folder | Doc / entry point |
|---|---|---|
| Script | `video/SCRIPT.md` | 10 scenes: time slot, visuals, voiceover line. **To be rewritten** (see below). |
| Footage | `video/footage/` | **[footage/README.md](video/footage/README.md)**: how real clips are recorded and how to script a new scene. |
| Voice | `video/audio/scripts/vo.py` | Libra TTS (`Ekam/Libra-TTS`, venv `video/.venv-tts`). |
| Music | `video/audio/scripts/music.sh`, `music2.sh` | ACE Music (`/Applications/ACE Music.app/Contents/MacOS/acemusic`). |
| SFX | `video/audio/scripts/sfx.sh` | ffmpeg-synthesised whooshes/risers (Stable Audio SFX weights are not on either machine). |
| Mix | `video/audio/scripts/mix_variants.py`, `video/film/scripts/mix.mjs` | Beat-synced music, VO placement, ducking, −15 LUFS. |
| Picture | `video/film/` | **[film/README.md](video/film/README.md)** + section 2.5 below: C++ ray tracer, `timeline.json`, `styles.json`. |
| Mux | `video/audio/scripts/mux.sh` | master + mix → `renders/final/NN_<style>_<music>_<voice>.mp4`. |
| Review page | `video/options/` | Local page for comparing music, voices, styles and finished films. |

Everything big is gitignored (`*.wav`, `*.mp4`, `renders/`, `footage/clips/`, `footage/work/`, `film/chunks/`,
`film/stills/`, `cpp-3d-styles/`, venvs). Scripts, timeline, styles and docs are committed. Commit only your own paths
(`git commit -- homepage/...`); never `git add -A` in this repo.

### 2.1 Footage (real UI, scripted model)

Real Core (scratch `NEXUS10_HOME` + scratch `HOME`, free port, never the user's `~/.nexus`), real tools, scripted model
(`footage/scripts/demo_core.py`, `scenes.py`, `scenes_browser.py`). Rune desktop and phone record with
`nexus-rune --realtime --video` + `--script` taps. The TUI records in xterm.js in headless Chromium via CDP screencast,
retimed to 60 fps. All clients of a scene record against the **same** Core, so live sync is real.

Clips in `footage/clips/` (1920×1080 60 fps unless noted):

| Scene | Clips |
|---|---|
| 2 sync | `02_tui`, `02_rune`, `02_phone` (1290×2796) |
| 3 providers | `03_providers_{tui,rune}`: Claude, OpenAI, Copilot (Gemini models via Copilot), Ollama; model picker, mid-session switch |
| 4 sub agents | `04_{tui,rune}`: scout + 2 builders, steer a working child |
| 5 fork | `05_fork_{tui,rune}`: 3 forks; cached-token numbers are scripted |
| 6 browser | `06_browser_{tui,rune}`, `06_comment_{tui,rune}`, `06_page_comment` (real CEF engine, real Rune page-comment UI) |
| 7 MCP | `07_mcp_{tui,rune}`: real stdio MCP server `footage/scripts/demo_mcp.py` |
| 8 skills | `08_skills_{tui,rune}`: SKILL.md dropped in mid-session, loaded next turn (no "Skills changed" toast in Rune) |
| 9 montage | `09_code_{rune,tui}`, `09_ask_rune`, `09_automation_rune`, `09_worktree_{rune,tui}`, `09_manager_rune`, `09_inspector_{rune,tui}`, `09_mermaid_{rune,tui}`, `09_terminal_rune` |

Known footage issues:
- The footer shows a long workspace path (`~/repos/nexus/homepage/video/footage/work/02-sync/ws`). Re-record with a
  short one (for example `~/code/shop-api`) by changing where `capture.py` creates the workspace.
- No Firecrawl clip: Firecrawl is installed (`firecrawl-local`) but the Core runs under a scratch `HOME` and cannot find it.
- The TUI shows no inline images, and its `automation` approval and terminal-dock shortcut didn't work in capture.
- Building the clients: `cargo build` in `nexus-tui/` and `nexus-rune/`; `npm install` in `footage/scripts/webterm`.

### 2.2 Voice

- **The user liked the `jon` voice** (Libra TTS, `style="cheerful"`, `pace="fast"`). Its 10 scene files are kept in
  `audio/vo/jon/` as the reference for the target voice. Everything else was deleted.
- Command (from `video/audio/`): `../.venv-tts/bin/python scripts/vo.py all jon` (reads the voiceover column of
  `../SCRIPT.md`; `vo.py all jon 3` redoes one scene). Note: the script writes `nina` to `vo/` and others to `vo/<voice>/`.
- Next TTS to try (user request), in order:
  1. **LFM3 Omni** (speech output), aiming for a jon-like voice: weights `/Users/santa/repos/kinnam/weights/LFM3-Omni-2B-MLX-8bit`
     (MLX, 8-bit). Earlier work on it may be in the worktree `/Users/santa/repos/kinnam-omni-voice` (a kinnam branch);
     check there for a working runner before writing one.
  2. **Fish Audio drama** (`/Users/santa/repos/kinnam/weights/fish-audio-drama-3-4bit`). **The download is incomplete**:
     `model-00001.safetensors.part`/`.chunks` and missing shards 00002 and 00004. Finish it (see the download notes in
     `kinnam/AGENTS.md`: use parallel range requests, or rsync from `hamming` if it's there) before using it.
- Memory budget on this Mac: ≤ 16 GB. `hamming` (M4, 16 GB, `ssh hamming`) is free to use.

### 2.3 Music

- ACE Music, instrumental, 150 s: `acemusic service start`, then
  `acemusic run "<description>" --duration 150 --seed N -o out.wav --format wav --json -q`, then `acemusic service stop`.
  About 1.3 s of compute per second of audio. Don't run it while a kinnam Ideogram worker is running.
- Tried and rejected as "not interesting enough": progressive house 128 BPM (seed 33), synthwave 126 (11), future
  garage 124 (22), nu-disco 118 (44), liquid drum & bass 172 (55). All deleted.
- **User direction: synth, cyberpunk.** Generate several candidates (dark driving synth, cyberpunk/darksynth, 120–130
  BPM, heavy bass, arpeggios, big drop), then let the user choose.
- Beat sync: `mix_variants.py` measures BPM (comb search on the onset envelope), time-stretches with `atempo` to the
  edit tempo (no `rubberband` in this ffmpeg), puts a bar-aligned drop exactly on a chosen cut, loops cleanly over
  silent tails and fades out over the last 2 s.

### 2.4 Mix

`audio/scripts/mix_variants.py` (and the older `film/scripts/mix.mjs`): each VO line is normalised (−16 LUFS),
placed per scene, and music ducked −20 dB under the voice (−10 dB in the cold open). The result is two-pass
`loudnorm` to −15 LUFS, TP −1.5. Measure the **real** VO durations with ffprobe; never trust a stale `durations.json`.
`mix_variants.py` still has the old combo list hard-coded; update it for the new voice and music.

### 2.5 Picture: the C++ renderer (`video/film/`)

The user asked for the **Code to Video (C++)** skill (https://github.com/petergpt/cpp-3d-styles, cloned to
`video/cpp-3d-styles/`, gitignored), **not HyperFrames** (a HyperFrames edit was built and then deleted).
Read `cpp-3d-styles/AGENTS.md` and `skills/code-to-video-cpp/SKILL.md`. The skill demands an independent review by
"GPT-6.3-Astra with the Video Tool plugin": that isn't available here, so say a review is missing rather than claim it.

- CPU ray tracer: footage plays as emissive textures on glossy 3D screen slabs, with thin-lens depth of field, floor
  reflections, bloom, flat captions and the `mark.svg` logo as a vector.
- Build: `clang++ -std=c++20 -O3 -ffp-contract=fast -fno-math-errno src/render.cpp -o render`.
- Still: `scripts/still.sh <style> <scene> <local s> <out.png> [spp]`.
- Master: `scripts/master.sh <style> [s03 s04 | concat]`: one resumable chunk per scene in `chunks/<style>/`, then concat.
  `THREADS=n`, `STEP=2` (preview). `scripts/preview_full.sh <style> <out> [w h spp]` makes a 540p film in about 2 minutes.
- Speed at 1080p, 10 spp: about 0.27–0.39 s per frame. A full film (8747 frames) takes 45–55 min per style on one Mac.
  Copy `film/`, `footage/clips` and the fonts to `hamming:~/nexus-film/` and render there in parallel (it was used that way).
- `timeline.json`: scenes (start, duration, objects, camera), captions in global seconds (`*accent*` markup), music, sfx.
  - Objects: `screen`, `text`, `node`, `line`, `logo`. Properties are constants or `{"keys":[{"t","v","e"}]}`.
  - Camera keys: world `{eye, look, width}` or focus `{focus:<screen>, uv:[u,v], srcw:<source px across frame>, yaw, pitch}`.
  - `scripts/author.py` generates scenes 1 and 3–10. Scene 2 is hand-written. Edit `author.py`, not those scenes in the JSON.
- `styles.json`: the look as data:
  - `507`: black-on-black rim light.
  - `506`: white seamless.
  - `528`: functionalist grey/orange.
  - `503`: wet neon night.
  - `leaf`: a photographed matte screen with window light, swaying palm-leaf shadows and dust, from a photo the user sent.
  - Light styles use the `backdrop` and `colorLight` object flags.

---

## Status and next steps

State on 2026-12-14: 10 full films (5 styles × music/voice combinations) were made, reviewed by the user, and
**deleted at the user's request**. Kept: footage clips, the jon voice, scripts, the renderer, timeline, styles and docs.

User feedback, which defines the next version:

1. **Restructure fully.** Keep the overall cut and pacing, which the user called good. Rewrite `SCRIPT.md`:
   - **Jokes:** better ones.
   - **Timing:** a dramatic pause before each punchline; the delivery was too rushed.
   - **Facts to keep:** Nexus runs on your laptop as a server; many clients; it keeps running when clients close.
   - **Features:**
     - phone app
     - providers
     - sub agents you can message and continue
     - self-forking on the prompt cache
     - browser + page comments
     - MCP
     - skills learned mid-session
     - the built-in sandboxed Python kernel (Monty) behind the `code` tool
     - Firecrawl and browser use
     - asking the user questions
     - automations
     - automatic worktree management
     - Manager, inspector
2. **Voice:** jon-like. Try the LFM3 Omni model first, then Fish Audio drama (section 2.2). Leave real pauses: render
   each sentence separately and place it on the timeline, rather than one fast block per scene.
3. **Music:** more interesting, synth/cyberpunk (section 2.3). Re-sync the cuts to the new tempo.
4. **Visuals: what's on screen must be better.**
   - **Zoom:** shots are sometimes zoomed in too far or not set on the right thing. Framing was estimated from 640 px
     thumbnails, so verify every target in 1080p stills.
   - **Crisp text:** frame with `srcw` ≥ 1400 (≥ 0.73 source px per output px), keep yaw and pitch near 0 on reading
     shots, and turn depth of field, bloom, grain and halation off over text.
   - **Known misses:** the giant blurry "Nexus" overlay in scenes 1 and 10, the tiny install line in scene 10, the
     neon floor streaks over text in style 503, and the scene 1 logo beat (6.1–9.8 s), which is a plain pull-back.
   - **Re-record footage:** use a short workspace path and slower, clearer actions where a shot needs time to read.
5. **Then** render a quick preview, check it, render the masters (all styles the user wants), mix, mux, make WebM copies,
   and refresh the review page. Merge `homepage-redesign` and deploy only when the user says so.

Rules that came from the user during this work:
- No "Rune" on screen.
- It runs on your laptop.
- Super close-ups, but the text must stay readable.
- Offer 3–5 options for style, music and voice.
- Keep the film ≤ 2:30 at 1080p60.
- Don't deploy until asked.
