# 08 — Other IDE aspects (Rune + TUI)

**Status:** Explorer landed in Rune (2026-12-23); breadcrumbs, split editors, open editors, zen and the written LSP
note remain. **After:** 05 (same tab/editor files).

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

## Explorer (landed 2026-12-23, Rune only)

The explorer actions are implemented and tested in `nexus-rune` (inline new file/new folder/rename in the tree row,
Trash confirmation with dirty-tab preservation, duplicate, Copy Path / Copy Relative Path, Collapse all, Open in
integrated terminal for workspace roots, tree drag-and-drop with 700 ms hover expand, folder confirmation, refused
self/descendant/existing destinations, file Undo notice, no Finder drops, auto-reveal client setting, and session
adopted outside folders via **Open Folder…** with `/api/fs/list` completion and `/api/fs/mutate`). Rename/move remaps
open tabs, buffers, unsaved edits and undo history; host files behave the same through `/api/fs/mutate`. The TUI is
unchanged and the new manifest commands are `clients = "rune"`. Behavioral notes are in
[docs/files.md](../../docs/files.md#explorer-rune).

## LSP follow-up (written, not built)

- **Server manager:** Core owns language-server lifecycle, continuing the manager design from [16](16-lsp-kernel.md).
  It starts one server process per workspace root and language from `[lsp.servers]` config, speaks LSP over stdio,
  restarts with backoff, and reports health and capabilities. No client launches or supervises a server.
- **Where it runs:** on the machine Core runs on, beside the workspace files. Workspace documents route through the
  workspace/session root the client already uses; host-only documents (`/api/fs/*`) are available only to the
  trusted local client, matching the host file trust rule.
- **How results reach both clients:** Core exposes one versioned event stream and request routes under `/api/lsp`
  keyed by resolved document URI and revision. Clients send `didOpen`/`didChange`/`didSave`/`didClose` from editor
  buffers (debounced), request completion, hover, definition and formatting edits, and receive versioned
  `publishDiagnostics`. Core only applies/publishes results for the current document revision and clears diagnostics
  on close. Both Rune desktop/web and the TUI can consume the same interface; Rune shows a Problems panel and inline
  diagnostics, completion/hover/definition popovers, and format-on-save.
- **Cost:** Core server supervision/config plus LSP framing and document sync (roughly 1–2k lines), shared wire
  types/validators in `interface/`, and a larger client UI pass in both clients (diagnostics store, completion and
  hover surfaces, Problems panel). Building it needs the user's approval; this note is only the design.
