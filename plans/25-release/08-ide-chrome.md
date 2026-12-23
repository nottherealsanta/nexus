# 08 — Other IDE aspects (Rune + TUI)

**Status:** In progress (wave 3). **After:** 05 (same tab/editor files).

**Landed in Rune (editor/layout half, 2026-12-23):** split right/down, move tab and drag tabs already existed and
were kept. Breadcrumbs replace the source and media header paths with folder segments and a sibling dropdown
(`nexus-rune/src/breadcrumbs.rs`); `layout.focus_group_1..4` bind Ctrl+1..4 to reading order (Rune desktop/web,
`cmd+1/2` keep the sidebar tabs, a focused terminal keeps its Ctrl+digit keys); `layout.zen` (Ctrl+X `z`) hides the
rail, sidebars and top bar for the focused group, restores exactly on toggle or Esc fallback, is never persisted,
and shows a clickable waiting pill for hidden approvals/questions. Diff tabs keep their header, and there is no
TUI, phone or NSH change. The editor LSP bullet and the optional Open Editors list are out of scope here (tabs
already show open editors; the user handles LSP separately).

- **Explorer actions:** new file / new folder inline in the tree, rename (`Enter`/`F2`), delete to trash with
  confirmation, duplicate, copy path / relative path, drag-and-drop move (Rune), "Open in integrated terminal" (uses
  the existing shells), collapse all, auto-reveal the active file (setting).
- **Breadcrumbs** above the editor: path segments, each a dropdown of siblings.
- **Split editors:** split right/down, move tab to the other group, drag tabs between groups (Rune; TUI uses
  commands), `⌘1/2/3` focus group. Check what `layout.rs` / `panes.rs` already support first.
- **Open editors** list in the Files view (optional; report if redundant with tabs).
- **Outside-workspace folders as roots:** "Open Folder…" adds a read/write browse root to the Files sidebar for the
  session (trusted client only, through 01), without making it a project.
- **Zen / maximize editor** toggle that hides the timeline and sidebars.
- **Follow-up written, not built:** editor LSP (completion, hover, go to definition, diagnostics/Problems panel, format on
  save). Write a short design note in this file: which server manager, where it runs (Core), how results reach both
  clients, and the cost. Build on the Core server manager from [16](16-lsp-kernel.md). Ask the user before starting it.

**Done when:** paired screenshots of explorer inline create/rename, breadcrumbs, a split editor; LSP note written.
