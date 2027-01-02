# 0.25 baseline — paired Rune / TUI screenshots

Captured 2026-12-23 on branch `release/25-wave1` (Prime `0b981b8c`, `nexus-rune` `f6bd6c6`, `nexus-tui` `d1beacd`), against an
isolated scratch Core (`mktemp` home, no provider calls, never the real `~/.nexus`).

| File | Client | State |
| --- | --- | --- |
| `files-expanded-rune.png` | Rune | Files sidebar with `assets`, `docs`, `src`, `src/widgets` expanded |
| `files-expanded-tui.png` | TUI | `[Files]` sidebar with every folder expanded |
| `source-tab-rune.png` | Rune | `src/main.rs` open in a syntax-highlighted editor tab |
| `source-tab-tui.png` | TUI | `src/main.rs` open in an editor tab with gutter and fold marks |
| `image-tab-rune.png` | Rune | `assets/screenshot.png` in an image tab (640 × 360) |
| `image-tab-tui.png` | TUI | `assets/screenshot.png` in an image tab (half-block render, 640×360 · 2.5 KiB) |
| `video-tab-rune.png` | Rune | `assets/clip.mp4` in a video tab with transport controls |
| `video-tab-tui.png` | TUI | `assets/clip.mp4` tab showing the shared binary-file info card (video/mp4, 9.2 KiB) |
| `git-diff-rune.png` | Rune | Git sidebar with `Staged Changes` / `Changes` and the `src/main.rs` split diff tab |
| `git-diff-tui.png` | TUI | `[Git]` sidebar with the nested change tree and the `main.rs` unstaged diff tab |
| `command-palette-rune.png` | Rune | Command palette open (236 commands) |
| `command-palette-tui.png` | TUI | Command palette open (1 of 233 commands) |
| `live-markdown-rune.png` | Rune only | Live Markdown for `docs/19-rune-ux.md`, paragraph starting at line 11 active: gutter shows `1`, double outline, blank area below the text (known bug) |
| `header-tui.png` | TUI only | Header with the Manager braille-dot control visible on the right (light theme) |

Rune snaps are `--size 1440x900 --theme light` at the default 2× scale (`2880×1800` PNG). TUI frames are `170x50 --light`,
converted from the dumped SVG at 8.4 × 18 px per cell (`1429×901` PNG).

## Re-running

Prerequisites: built `nexus-tui/target/debug/nexus-tui` and `nexus-rune/target/debug/nexus-rune`, `nexus-core/.venv`,
`ffmpeg`, `python3`, `lsof` and headless Chromium (or Google Chrome; `CHROME` overrides). Uses the screenshot skills' tools:
TUI `--dump-frame --keys --svg` + headless Chromium (as in `nexus-tui/tools/shots.sh`) and Rune
`--realtime --at --size --theme light --snap` with `--script` for taps/keys (as in `nexus-rune`'s smoke tests).

```sh
# From the Prime root (this worktree). Pick a free port; 47925 is the default.
ROOT=$(mktemp -d /tmp/nexus25-baseline.XXXXXX)
reports/25-baseline/seed.sh "$ROOT" 47925        # scratch home + workspace + one Core on 47925
reports/25-baseline/capture.sh "$ROOT" reports/25-baseline
reports/25-baseline/seed.sh "$ROOT" stop         # stops only that Core
```

`seed.sh` creates `$ROOT/home` (mode 700, `onboarded = true`, `manager.enabled = true`, no real state), and
`$ROOT/ws/demo`, a git repo with:

- `src/main.rs`, `src/widgets/mod.rs`, `src/widgets/button.rs` (nested folders and source files);
- `docs/notes.md`, `docs/19-rune-ux.md` (a copy of `plans/complete/25-release/19-rune-ux.md`), `README.md`;
- `assets/screenshot.png` (640×360 testsrc, ffmpeg) and `assets/clip.mp4` (320×180, 2 s H.264, ffmpeg);
- after the initial commit: a modified `src/main.rs` and an untracked `src/scratch.rs`;
- one project `demo` and one session `Refactor the loader`, seeded with
  `nexus-tui/tools/webterm/seed_messages.py` so both clients open a populated session.

`$ROOT/env` records `BASELINE_HOME`, `BASELINE_PORT`, `BASELINE_WS`, `BASELINE_PROJECT` and `BASELINE_SESSION`.
`capture.sh` resets `tui.json` before every TUI frame and `rune-layouts.json` / `rune-markdown-mode.json` before every
Rune frame, so each shot starts from a clean client layout.

### Per-state driver controls

| State | TUI `--keys` (with `--open first`) | Rune `--script` taps/keys |
| --- | --- | --- |
| files-expanded | `alt+2 alt+h enter down down down enter down down down enter down enter` | tap `Files`, `assets`, `docs`, `src`, `src/widgets` |
| source-tab | expanded keys + `down down down enter` | tap `Files`, `src`, `src/main.rs` |
| image-tab | `alt+2 alt+h enter down down enter` | tap `Files`, `assets`, `assets/screenshot.png` |
| video-tab | `alt+2 alt+h enter down enter` | tap `Files`, `assets`, `assets/clip.mp4` |
| git-diff | `ctrl+p git enter alt+h down down enter` | tap `Git`, `Changes-src/main.rs` |
| command-palette | `ctrl+p` | `{"type":"key","name":"p","cmd":true}` |
| live-markdown (Rune) | — | tap `Files`, `docs`, `docs/19-rune-ux.md`, `md-live`, `md-block:docs/19-rune-ux.md:5` |
| header (TUI) | none (Manager enabled in Core config) | — |

The command palette is opened unfiltered; the Git diff is the unstaged modification of `src/main.rs`.
