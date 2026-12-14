# Nexus demo — edit project

HyperFrames composition for the 145.78 s Nexus demo: 1920×1080, 60 fps, 128 BPM beat grid
(0.46875 s per beat). Rendered by `./render.sh` to
`homepage/video/renders/nexus-demo-1080p60.mp4`.

```
index.html                 root: scene hosts, captions host, one audio track (assets/mix.wav)
compositions/s01…s10.html  one scene each, all timings local to the scene
compositions/captions.html punchline pops (absolute times, one captions host)
assets/film.css            shared look: palette, fonts, windows, phone, captions, placeholder card
assets/fx.js               shared GSAP helpers (title reveals, window entrances)
assets/clips.js            clip map — swap footage here
assets/vendor/gsap.min.js  pinned GSAP 3.15.0 (no CDN at render time)
timeline.json              scene slots, VO offsets, SFX hits (read by the audio mix)
scripts/mix.mjs            VO placement, music ducking/fade, SFX, loudnorm → assets/mix.wav
render.sh                  footage sync → mix → check → render → ffprobe
```

## Scene slots

| # | Scene | Start | Length | Beats | Footage |
|---|-------|-------|--------|-------|---------|
| 1 | Cold open | 0.00 | 9.84 | 21 | 02/04 flash cuts |
| 2 | One Core, every client | 9.84 | 21.09 | 45 | 02_tui, 02_rune, 02_phone |
| 3 | Providers | 30.94 | 12.19 | 26 | 03_providers_rune |
| 4 | Sub agents | 43.13 | 21.09 | 45 | 04_rune, 04_tui |
| 5 | Self-forking | 64.22 | 13.13 | 28 | 05_fork_rune |
| 6 | Browser + comments | 77.34 | 15.94 | 34 | 06_browser_rune (placeholder) |
| 7 | MCP | 93.28 | 8.91 | 19 | 07_mcp_rune |
| 8 | Skills, mid-session | 102.19 | 12.19 | 26 | 08_skills_rune |
| 9 | Montage | 114.38 | 20.16 | 43 | 09_* (placeholders) |
| 10 | Outro | 134.53 | 11.25 | 24 | graphics |

Scenes 5 and 7 are 1 s longer than v1 of the script; the time comes from scenes 2, 4 and 10.
Every scene cut and the montage slots sit on the 128 BPM grid.

## Swapping footage in

Footage is captured outside the project (`homepage/video/footage/clips/`, gitignored) and copied into
`assets/clips/` by `render.sh`. Every missing shot is a **labelled placeholder card** over a dark slate.

1. Drop the capture into `homepage/video/footage/clips/` (or copy it straight into `assets/clips/`).
2. Open `assets/clips.js` and set the key's path, e.g.

   ```js
   "06_browser": "assets/clips/06_browser_rune.mp4",
   ```

That is the whole change. At mount the scene swaps the video's `src` from the placeholder slate to the
file and hides the card. Scenes already wired to real footage use direct `src` attributes.

Clip keys: `03_providers`, `05_fork`, `06_browser`, `07_mcp`, `08_skills`, and one per montage slot:
`09_code`, `09_firecrawl`, `09_browser`, `09_ask`, `09_automations`, `09_worktrees`, `09_manager`,
`09_voice`, `09_inspector`. The montage slot label and `.ph-file` line name the expected filename.

If a clip comes in at a different resolution or aspect, the window body stays 16:9 and the video is
`object-fit: cover`; adjust the slot's `data-media-start` in the scene file to skip setup frames.

## Audio

`scripts/mix.mjs` places `audio/vo/NN.wav` one beat into its scene, ducks the music by −20 dB under each
voice window (−10 dB in the cold open) with 0.25 s ramps, leaves it at full level in the gaps, fades the
last 2 s, adds the SFX hits from `timeline.json`, then two-pass `loudnorm`s the mix to −15 LUFS / −1.5 dBTP.
SFX: five whooshes (one on the first flash cut, four scene cuts), a riser into the outro mark, two marks; nothing on every cut.

## Render

```sh
./render.sh            # delivery: CRF 18, 60 fps, h264 + AAC 192k
./render.sh draft      # fast iteration
```

The render is written to `../renders/` (gitignored). `check` must pass before the render (`--strict`).
