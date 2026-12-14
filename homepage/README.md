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

## 2. The demo video: pipeline (current state, 2026-12-14)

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
| Script | `video/SCRIPT.md` | v2.3. VO lines are machine-readable: `- <id> \| <pause before s> \| <text>`, one TTS file per line. Shots table + framing rules below the lines. |
| Footage | `video/footage/` — **[footage/README.md](video/footage/README.md)** | 32 clips in `footage/clips/`, **3840×2160 60 fps h264** (Rune `--size 1920x1080 --scale 2`; TUI xterm.js DOM renderer, DPR 2, font 16, 198×56 cells); phone `02_phone` 1290×2796. Old versions in `clips/v1/`, `clips/v2_720/`. 4K stills in `footage/work/stills_v4/`. |
| Voice | `video/audio/scripts/vo_lines.py` | Libra TTS (`Ekam/Libra-TTS`, venv `video/.venv-tts`), voice **jon**, profile `jon_cheerful_v23` (style cheerful everywhere, no tags). Files in `audio/vo/jon_cheerful_v23/<id>.wav`, `durations.json`, `slots_v6.json`. ASR-checked with whisper.cpp base.en. |
| Music | `video/audio/scripts/music3.sh`, `music_info.py` | ACE Music. User picked **track 3 "outrun aggressive arps"** (`audio/music/v3/03_outrun_aggressive_arps.wav`, seed 73, 129.6 BPM). |
| Mix | `video/audio/scripts/mix_v6.py` | `audio/mix/v6_jon_cheerful_outrun.wav` (146.9 s): lines placed at slot start + script pauses, **flat music bed at −14 dB under the whole film (no rises; the user disliked short swells)**, drop on the scene 9 start, −15 LUFS / TP −1.5. `beats_v6_outrun.json` = beat/bar grid. |
| Picture | `video/film/` — **[film/README.md](video/film/README.md)** | C++ ray tracer (the user chose the "Code to Video (C++)" skill, https://github.com/petergpt/cpp-3d-styles cloned to `video/cpp-3d-styles/`; **not HyperFrames**). `film/scripts/author.py` builds `timeline.json` from one config `film/scripts/profile.json` (script, slots, durations, beats); handles 4K textures. Styles in `styles.json` (507, 506, 528, 503, leaf). |
| Preview | `video/renders/preview/v3_507_preview.mp4` | Last preview (540p30, 146.9 s, style 507, outrun mix). Stills `renders/preview/stills_507/`. **The user reviewed this and gave the direction below.** |
| Mux / review | `audio/scripts/mux.sh`, `video/options/` | Not done for v6. |

Renderer notes: build `clang++ -std=c++20 -O3 -ffp-contract=fast -fno-math-errno src/render.cpp -o render`;
stills `scripts/still.sh <style> <scene> <local s> <out.png> [spp]`; preview `scripts/preview_full.sh`; masters
`scripts/master.sh` (resumable per-scene chunks). ~0.3 s/frame at 1080p 10 spp; render on `hamming` too
(`ssh hamming`, M4 16 GB, `~/nexus-film/`). Timeline objects `screen`, `text`, `node`, `line`, `logo`; camera keys
world `{eye, look, width}` or focus `{focus, uv, srcw, yaw, pitch}` (`srcw` in source px). The skill demands an
independent review by "GPT-6.3-Astra with the Video Tool plugin": not available here, so say it's missing.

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

## Next version: user direction

The user watched `renders/preview/v3_507_preview.mp4` and asked for all of the following. **Nothing below is
implemented yet.** Rules from earlier still apply: no "Rune" on screen; it runs on your machine; offer 3–5 options
when choosing music/style/voice; don't deploy until asked; text on screen must be readable.

### Length, voice, music
- **Make it short: ~1.5 min (90 s).**
- **Voice at 1.3× speed** (same jon cheerful voice). Do it with a clean time-stretch of the rendered lines (no pitch
  change; ffmpeg `atempo=1.3` or better), or Libra `pace="fast"` if that sounds better — compare and check ASR.
- **New music, same vibe as the outrun track (track 3), 90 s long.** Generate with ACE (start from the track 3 prompt
  and seed 73 in `audio/scripts/music3.sh`, `--duration 90`), a few candidates, let the user pick. Keep the flat bed
  (no volume rises), place the drop on a key cut.

### Look
- **Font: OpenMono everywhere** — captions, the logo wordmark, any text in the film (OFL, in the homepage worktree
  `fonts/`). **Logo should be in this font.**
- **No orange theme: just white and black.** Remove the orange accent from captions, logo, underline, highlights.
- **"Take inspiration from this photo, or the aesthetics of the video."** The user referenced a photo in that
  message, but it was not attached in this session — **ask the user for it.**
- **Captions: OpenMono, no background pill**, and find more interesting ways to show them (kinetic type, reveals,
  typed-out text, placement tied to the UI — your proposal; show the user options).
- **Camera: fewer flat extreme close-ups.** Shots can be farther away and in 3D — "a close-up 3D way" (angled
  screens in space, depth, parallax) rather than flat crops. To keep text crisp when moving close, the user suggests
  **finding the best local super-resolution model** (search for it; must run on this Mac/hamming) and upscaling the
  frames/clips used in close-ups.
- **The real browser must be in dark mode** — the pricing page in scene 6 is the only light part of the film. Make
  the demo page (and browser chrome if shown) dark; re-record the 06 clips.

### Script / scenes
- Wording: **"your laptop" → "your machine"** (VO, captions, everywhere).
- **Sub agents (scene 4):** don't say "delegates" and then explain — remove that line and just show it. Instead of
  the right sidebar, show **the context timeline, then click on the sub agent and look at the sub agent's own
  timeline**. Remove "Finally, a colleague who reads the whole thread." (Needs a footage re-record: Rune clip that
  clicks into a child session.)
- **Forking (scene 5):** say it simply: if the agent decides there are many paths, it can fork itself, and the forks
  share the prompt cache, so it's cheap. Something like that.
- **Skills (scene 8):** just show the **`/learn` command**, and say it can be used at any point in the session.
  (Needs a footage re-record showing `/learn`.)
- **Remove "Even the bad ideas."** (scene 9).
- **Outro (scene 10):** remove `nexus.santa.build`; remove the install script. Just the logo on top and the word
  **"nexus"** in OpenMono below it.

### Suggested order
1. Get the photo from the user. Rewrite `SCRIPT.md` for ~90 s with the changes above; show the user the new lines.
2. In parallel: music candidates (90 s); super-resolution model search + test on one 4K still; footage re-records
   (dark browser page, scene 4 child-timeline click-through, scene 8 `/learn`).
3. Voice: re-render changed lines, apply 1.3×, recompute slots (`vo_lines.py`, new profile/slots file).
4. Film: OpenMono, black-and-white, new caption treatment, 3D camera language, new outro; `profile.json` → new
   slots/beats; stills check at 1080p; 540p preview for the user.
5. After approval: masters (ask which styles), mix, mux, WebM, refresh `video/options/`. Merge `homepage-redesign`
   and deploy only when the user says so.
