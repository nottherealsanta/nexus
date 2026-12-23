# 05 — Make the code editor good (Rune + TUI)

**Status:** Done 2026-12-23 (Rune only); see [Result](#result-2026-12-23). **After:** 00. **Then:** 08.

## Today

Rune's existing FindBar, case toggle, replace one/all, line numbers and source line-jump machinery now have
visible footer controls, ⌥⌘F, ⌃G (`line[:column]`), and a position/selection display. Native ⌘O uses picker grants
and conflict-checked local saves; it does not require step 01. Markdown offers Source, Live and Rich, with a
client-local default under Editor settings. Rich is the initial default and uses the rendered prose typography.
The header uses labelled icon controls for modes, settings, changes, reload and save.
Rich supports paragraphs and ATX headings with common inline
marks. Use Live or Source for other structures. Undo depth still needs comparison.

**2026-12-22 decision (Rune only, TUI unchanged):** macOS ⌘O uses the native picker and allows saving selected
text files anywhere. This is separate from step 02 Quick Open and does not rebind ⌘P or widen Core access.
Keep source editing; offer a setting for live Markdown (active block exposes syntax) or rich editing directly
in formatted text, not a split preview. Include find/replace, line numbers, position and go-to-line.

## Rune Live Markdown: active block and source line numbers

**Required for 0.25 (Image A, 2026-12-23).** Open [19-rune-ux.md](19-rune-ux.md) in Live mode and click
the paragraph beginning “The current screenshots”. At `3007ce40` this is source line **11**, but the gutter
shows **1**. The active block also has two orange outlines and a large blank area below the text.

- [x] Show the current buffer’s one-based source line numbers, counting blank lines and Markdown syntax above
  the block. Number each physical line once, not each wrapped row. The gutter, cursor position and Source mode
  must agree after inserting or deleting lines, including unsaved edits above the block.
- [x] Keep the edit area in the flow of the page. Fit its height to the text as it wraps, grows or shrinks.
  Align the text with surrounding prose, use a quiet gutter and one clear focus cue instead of nested borders.
  Keep Markdown syntax legible without highlighting ordinary prose as code.
- [x] Add a regression test for a wrapped paragraph and a multiline block away from line 1. Compare Live and
  Source before and after edits. Review before/after screenshots with [18](18-rune-visual-polish.md) on web
  and macOS at narrow and wide widths, including the transition into and out of editing.

## Scope (VS Code baseline)

**Client split (2026-12-23, client rule):** all of this is **Rune only**. The TUI keeps its current file view, editor,
find/replace and keys; none of its behavior changes. Rune-only rows use the manifest's existing convention
(`clients = "nsh"`, `keys.nsh`) and get one porting ledger row. This replaces "keys for both clients" below.

1. **Navigation:** go to line (`⌃G`), find in file with match count, regex/case/word toggles, replace; **find in
   files** (`⌘⇧F`) as a sidebar panel using Core search with results grouped by file, click → line.
2. **Editing:** multi-cursor (`⌥`-click, `⌘D` next occurrence, `⌥⌘↑/↓`), line move/duplicate (`⌥↑/↓`, `⇧⌥↓`),
   toggle comment (`⌘/`) per language, auto-indent on Enter, bracket matching and auto-close, indent/outdent with
   Tab, trim trailing whitespace and final newline on save (setting).
3. **View:** line numbers, current-line highlight, indentation guides, whitespace render toggle, word wrap toggle
   (`⌥Z`), sticky scroll optional (report, not required).
4. **Tabs:** dirty dot, preview tab (single-click opens italic preview, edit or double-click pins), close others / to the
   right, `⌘⇧T` reopen closed, `⌃Tab` MRU switch, save all (`⌥⌘S`), auto-save setting (off / after delay / on focus
   change).
5. **Status bar** for the active editor: `Ln, Col`, selection count, language, indentation (spaces/tabs, size),
   encoding, line endings; clicking language/indent opens a picker.
6. **Highlighting:** check the language list in `editor.rs:162–170` covers the top 25 languages (incl. TSX, TOML,
   YAML, Dockerfile, Makefile, shell, SQL, Swift, Kotlin); add missing ones from the existing highlighter.
7. Large files: open > 1 MiB read-only in chunks or show the info card — keep the cap, but say why.

Every new command goes in the manifest with keys for both clients; TUI keys may differ where the terminal cannot carry
the chord (list them; that is a key difference, not a feature difference).

**Done when:** each item has a test or a screenshot pair; manifest check green; the gap list from "Today" is closed.

## Result (2026-12-23)

Behavior: `docs/layout.md` and `nexus-rune/README.md`. Stills: `reports/25-wave1/05-live`, `05-editor`, `05-tabs` and
`05-search`; `web/` has the same checks in a real web build (1200 and 760 px wide).

- **Live Markdown:** the active block shows real source lines, is measured at its actual width and has one thin accent
  rule. Prose keeps the prose font; code fences and tables stay monospace.
- **Navigation, editing, view, status bar, highlighting:** as scoped. Settings are together in Settings › Editor.
- **Tabs:** as scoped. The framework reports no key-up for `⌃Tab`, so each press switches at once and the recent order
  settles after 1.5 s. Browsers reserve `⌃Tab` and `⌘⇧T`, so on the web those two are palette-only.
- **Find in files:** Core `GET /api/project/{id}/files/grep`, `rg` or an equivalent Python scan. `⌘⇧F` searched
  sessions in Rune before; session search keeps `⌘K`, the palette and `/search`.
- **Limits:** whitespace shows as background marks, not dots, and indentation guides are left out above 256 KiB,
  because the toolkit's editor has no API for either. Sticky scroll (optional) is not built. Files over 1 MiB keep
  the info card, which now says why.
