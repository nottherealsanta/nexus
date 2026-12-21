# 03 — Images, video and other media from any folder (Rune + TUI)

**Status:** Not started. **After:** 01. **Parallel with:** 02, 04, 05, 06.

## Today

Rune shows images and plays `mp4/m4v/mov/webm` from the workspace via `/file/raw`; the TUI shows images, video is an
info card with "open in system app". Workspace only.

## Change

- Media tabs work for absolute paths through `/api/fs/raw` (01), same viewer code as workspace files.
- Image viewer: fit / 100 % toggle, zoom (`⌘+`/`⌘-`, pinch, wheel with `⌘`), pan, pixel size and file size in the
  header; animated GIF/WebP play; SVG rendered.
- Video: seek, play/pause on space, mute, loop toggle, duration in header; range requests so large files start fast.
- Audio (`mp3/wav/m4a/ogg/flac`): a simple player in Rune. PDF: open in the system app in both clients (no in-app
  PDF this release).
- TUI: images as today (now from any folder); video and audio keep the info card with "Open in system app" as the
  primary action. Record this as an existing, approved difference (ledger row 90 covers system-app opening) — confirm
  it still applies.
- Header shows the absolute path for outside-workspace files, with "Reveal in Finder".

**Done when:** paired screenshots (PNG zoomed, GIF, video playing, outside-workspace header); tests for routing by
extension and the trusted-client refusal message.
