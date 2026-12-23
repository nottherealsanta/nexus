# 03 — Images, video and other media from any folder (Rune only)

**Status:** In progress (Rune viewer; TUI stays as today). **After:** 01. **Parallel with:** 02, 04, 05, 06.

## Today

Rune shows images and plays `mp4/m4v/mov/webm` from the workspace via `/file/raw`; the TUI shows images, video and
audio are info cards with "open in default app". Workspace only.

## Change

- Media tabs work for absolute paths through `/api/fs/raw` (01), the same viewer code as workspace files. The
  host-file loader arrives with 01; the Rune viewer takes bytes and URLs from the existing loading functions.
- Rune image viewer: fit / 100 % toggle, zoom (`⌘+`/`⌘-` while an image tab is focused, ahead of whole-UI zoom,
  pinch, wheel with `⌘`), drag to pan, pixel size and file size in the header; animated GIF/WebP play and respect
  reduced motion; SVG rendered.
- Rune video: seek, play/pause on space, mute, loop toggle, duration in the header; range requests so large files
  start fast.
- Rune audio (`mp3`, `wav`, `m4a`, `ogg`, `flac`): a simple player (play/pause, seek, time, mute) over
  `rune::Player::audio`; no decoder dependency. An unsupported format falls back to the info card. Nothing
  autoplays audio on open.
- PDF: info card with "Open in default app" in both clients (no in-app PDF this release; Rune renders PDFs through
  the info card, not an in-app viewer).
- **TUI:** images as today (now from any folder); video and audio keep the info card with "Open in system app" as
  the primary action. This is a Rune-only capability change under the client rule (new capability; the TUI loses
  nothing) — record it as an approved client-specific difference in the porting ledger (row 90 covers system-app
  opening; confirm it still applies). `nexus-tui` is not touched by this step.
- Header shows the absolute path for outside-workspace files, with "Reveal in Finder" (01).

## Done when

Rune: tests for type routing by extension, image zoom/pan clamping and key priority, video loop and space
handling, reduced motion, and the unsupported-format fallback; screenshots of a zoomed PNG, GIF, SVG, video and
audio tab in dark and light; paired screenshots of the outside-workspace header (01). TUI: unchanged media behavior.
