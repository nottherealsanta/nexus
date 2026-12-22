# 05 — Make the code editor good (Rune + TUI)

**Status:** Partial — Rune-only local Open, navigation and Markdown modes landed; broader baseline below remains open. **After:** 00. **Parallel with:** 02, 03, 04, 06. **Owns:** `nexus-rune/src/editor.rs`, the
TUI editor tab code.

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

## Scope (VS Code baseline)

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
