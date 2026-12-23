# 06 — Diff viewer (Rune + TUI)

**Status:** Not started. **After:** 00. **Parallel with:** 02–05. **Then:** 07. **Owns:** diff rendering code in both
clients.

## Today

Git diff tabs for changed/untracked files; Rune buffer-diff (`editor.rs:545+`) with Diff/Text toggle; tool-edit diffs
render inline in the timeline/inspector (`plans/complete/60-edit-line-ranges.md:66–90`).

## Change

**Client split (2026-12-23, client rule):** Rune only. The TUI already shows side-by-side diffs when wide (110 cells
and up) and inline below that; it keeps this unchanged, which replaces the TUI line below. The TUI's `F7` (insert
`@path`) also stays. The Quick Open entry to Compare waits for [02](02-quick-open.md).

- One diff tab component: **side-by-side** and **inline** toggle (remembered), word-level highlights inside changed
  lines, collapsed unchanged regions with "expand N lines", next/previous change (`F7`/`⇧F7`), header with
  `+N −M`.
- Diffs are editable on the right (working-tree) side when the right side is the working copy.
- **Gutter change markers** in normal editor tabs (added/modified/deleted vs. `HEAD`), clicking one shows an inline
  peek with revert-this-change.
- **Tool edits:** "Open diff" on a timeline edit opens that edit's before/after as a diff tab; a turn's "Changed files"
  summary opens a multi-file diff view (stacked files, collapsible).
- **Compare:** "Compare with…" from the Files context menu and Quick Open (two files, incl. outside-workspace via 01),
  "Compare with HEAD / branch / commit".
- TUI: side-by-side when the width allows (≥ 140 columns), inline otherwise; same commands.

**Done when:** paired screenshots of side-by-side, inline, gutter peek and the multi-file view; tests for word diff
and region collapsing.
