# 04 — File link selection: sidebar inside, system outside (Rune + TUI)

**Status:** Not started. **After:** 01. **Parallel with:** 02, 03, 05, 06. **Owns:** `nexus-rune/src/markdown_links.rs`,
TUI link resolution (`nexus-tui/src/app.rs:6166–6185`).

## Today

Rune opens workspace files as tabs and reveals workspace folders in the Files sidebar; out-of-root targets give a
notice (`markdown_links.rs:89–130, 278–300`). TUI rejects `..` escapes.

## Design (decided)

| Target | Action |
| --- | --- |
| File inside the focused workspace (project or session worktree) | Open tab; `:line[:col]` moves the cursor |
| Folder inside the workspace | Reveal and expand in the left Files sidebar (open the sidebar if hidden) |
| File inside another known project/worktree | Open tab via that project (stat says `project_id`) |
| File outside every workspace | Open a Nexus tab through `/api/fs` (01); media goes to 03's viewer |
| Folder outside every workspace | Open in the system file manager (`/api/fs/open`, Finder `open`) |
| Missing path | Inline notice "not found", no tab |
| Untrusted (remote/phone) client, outside path | Notice explaining it only works on Core's machine |

- Recognize absolute paths, `~/…`, `file://` URLs and relative paths in timeline text, tool output and Markdown links;
  hover shows the resolved path and which action will happen.
- Context menu on a link: Open, Open to the side, Reveal in sidebar / Reveal in Finder, Copy path.
- `⌘`-click opens to the side (Rune); TUI uses its existing link key plus a modifier for the side.

**Done when:** a unit test per table row in both clients; paired screenshots of the hover tooltip and the context
menu; docs/files.md routing section.
