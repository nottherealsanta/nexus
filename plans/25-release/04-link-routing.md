# 04 — File link selection: sidebar inside, system outside (Rune only)

**Status:** Done 2026-12-23 (Rune only). **After:** 01. **Parallel with:** 02, 03, 05, 06. **Owns:**
`nexus-rune/src/open_path.rs`, `nexus-rune/src/markdown_links.rs`, `nexus-rune/src/media_view.rs`.

**Client split (2026-12-23, client rule):** Rune only. The TUI keeps its link resolution unchanged and rejects
out-of-root links (`..` escapes); it is not changed by this step.

## Today

Rune opened workspace files as tabs and revealed workspace folders in the Files sidebar; out-of-root targets gave a
notice (`markdown_links.rs:89–130, 278–300`). TUI rejects `..` escapes.

## Design (decided)

| Target | Action |
| --- | --- |
| File inside the focused workspace (project or session worktree) | Open tab; `:line[:col]` moves the cursor |
| Folder inside the workspace | Reveal and expand in the left Files sidebar (open the sidebar if hidden) |
| File inside another known project/worktree, or a session-less worktree Core cannot address | Open a Core-host tab by absolute path (`/api/fs/*`); media goes to 03's viewer |
| File outside every workspace | Open a Core-host tab by absolute path (`/api/fs/*`); media goes to 03's viewer |
| Folder outside every workspace | Open in the system file manager (`/api/fs/open`, Finder `open`) |
| Missing path | Inline notice "not found", no tab |
| Untrusted (remote/phone) client, outside path | Notice explaining it only works on Core's machine |

- Recognize absolute paths, `~/…`, `file://` URLs and relative paths in timeline text, tool output and Markdown links;
  hover shows the resolved path and which action will happen (Rune classifies lexically from the known roots, no
  stat).
- Context menu on a link: Open, Open to the side, Reveal in sidebar / Reveal in Finder, Copy path.
- `⌘`-click opens to the side (Rune).

**Done when:** a unit test per table row in both clients; paired screenshots of the hover tooltip and the context
menu; docs/files.md routing section. Rune's checks are met; the TUI keeps its existing behavior (see client split).

## Result (2026-12-23, Rune only)

- Shared opener in `nexus-rune/src/open_path.rs`: parser (absolute, `~/…`, `file://`, relative, `:line[:col]`, percent
  decoding with literal fallback) and `route`/`parse`/`place`. Public signatures unchanged.
  - Workspace file → tab (or side), cursor at line/column; workspace folder → reveal in the left Files sidebar, opening
    it if hidden.
  - Other-project and session-less/unaddressable worktree files, and every outside file, → Core-host tab by absolute
    path: text editor, image/video/audio viewer (`media_view`), PDF/info card. Host tabs show the absolute path and
    **Reveal in Finder**; saving is revisioned (`PUT /api/fs/file`, 409 `stale_file` kept), and a host reload fetches
    the new content.
  - Media uses `media_view::{is_image, is_player}` (audio and video), PDF stays on the info card whose **Open in
    default app** calls `/api/fs/open`.
  - Dirty buffers are kept on reveal/open; Open to the side reuses the right group; percent-decoding failure keeps the
    literal name; missing paths show "File not found".
- `markdown_links.rs`: assistant Markdown links, inline-code absolute/`~/file` paths (bypass the existence cache),
  plain user text and tool output (raw, read, shown) are linkified via the shared opener. Hover text names the resolved
  path and action; right-click opens the context menu (Open, Open to the side, Reveal in sidebar / Reveal in Finder,
  Copy path; web links get Open / Open to the side / Copy link); Escape closes it. Phone stays workspace-only.
- Live scratch Core end-to-end (real scripted Core, outside text/PNG/WAV/MP4, second project, missing path) screenshots
  in `reports/25-w2-04/`: `link-e2e-timeline.png`, `link-e2e-hover.png`, `link-e2e-menu.png`,
  `link-e2e-outside-text.png`, `link-e2e-outside-png.png`, `link-e2e-outside-wav.png`,
  `link-e2e-outside-mp4.png`, `link-e2e-second-project.png`, `link-e2e-missing.png`.
