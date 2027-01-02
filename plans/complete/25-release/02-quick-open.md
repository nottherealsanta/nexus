# 02 — `⌘P` Quick Open; `⌘⇧P` command palette (Rune only)

**Status:** Landed 2026-12-23. **After:** 01. **Parallel with:** 03, 04, 05, 06. **Owns:** the key changes in
`interface/manifest.toml` for `palette.open`, `editor.preview` and the new `files.quick_open`.

## Today

`⌘P` = `palette.open`. Markdown preview moved from `⌘⇧P` to `⌘⇧V` on 2026-12-23. No quick-open.

## Design (decided)

- **`files.quick_open`** — `⌘P`, Rune only (client rule). A centered picker like VS Code's:
  - Empty query: recent files (01), current session's open tabs first.
  - Typing: fuzzy workspace results (Core search), highlighted matched characters, relative path muted.
  - Query starting with `/`, `~` or a drive path: path completion from `GET /api/fs/list` (folders end in `/`,
    `Tab` completes), any file on Core's machine (trusted client only; otherwise a one-line explanation).
  - `:N` suffix jumps to line N; `@` prefix is reserved for symbols (not built, shows "not yet").
  - `Enter` opens in the current group, `⌘Enter` to the side; folders inside the workspace reveal in the Files
    sidebar, outside it open in the system file manager (same rule as 04).
- **`palette.open`** — moves to `⌘⇧P` in Rune. The TUI keeps `ctrl+p` for the palette and `ctrl+shift+p` for the
  Markdown preview. Settings stay reachable from it as today. Typing `>` in Quick Open switches to the palette (VS Code habit).
- **`editor.preview`** — `⌘⇧V` in Rune (user, 2026-12-23); still in the palette.
- Update the manifest text, `check_manifest.py` passes, keyboard docs updated.

**Done when:** Rune screenshots of empty/recent, fuzzy and absolute-path states; tests for ranking
display, path completion, `:line`, folder routing; manifest check green.

## Landed

- `files.quick_open` is a Rune-only manifest command with `keys.nsh = "cmd+p"`; `palette.open` now has
  `keys.nsh = "cmd+shift+p"` and keeps `keys.tui = "ctrl+p"`; `editor.preview` stays `cmd+shift+v` in Rune
  and `ctrl+shift+p` in the TUI. TUI unchanged.
- `nexus-rune/src/quick_open.rs`: empty query lists focused-session open tabs then recent files (deduped);
  typing uses Core's fuzzy search (`directories=1`) with name-first/directory-muted rows and Unicode-safe
  matched-character spans; `/` and `~` path completion lists `/api/fs/list`, folders end in `/`, Tab
  completes, Enter on a folder goes through `open_path`, and untrusted 403 `local_only` shows one line;
  `:line[:col]` is split in Quick Open without URL parsing/percent decoding so `#` and `%` names are
  literal; `@` shows "Symbols are not available yet"; `>` hands the rest of the text to the palette;
  Enter opens pinned, Cmd+Enter opens to the side, Up/Down/Tab/click/Esc work and Esc restores focus.
- Compare with… opens the same Quick Open picker and feeds the chosen workspace or host path into the
  compare path (`compare::choose_quick`).
- Tests cover ordering/dedup, highlighting including non-ASCII, path completion, line suffix, literal
  `#`/`%` names, `>` hand-over, stale replies, untrusted message, symbol message, Esc close, and both key
  bindings; `check_manifest.py` passes.
- Gap reported for the web build: browsers may reserve Cmd/Ctrl+P for Print. No alternative binding was
  invented; the manifest keeps `cmd+p` as decided.
