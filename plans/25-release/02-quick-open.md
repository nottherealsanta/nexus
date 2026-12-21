# 02 — `⌘P` Quick Open; `⌘⇧P` command palette (Rune + TUI)

**Status:** Not started. **After:** 01. **Parallel with:** 03, 04, 05, 06. **Owns:** the key changes in
`interface/manifest.toml` for `palette.open`, `editor.preview` and the new `files.quick_open`.

## Today

`⌘P` = `palette.open` (`manifest.toml:1427–1433`); `⌘⇧P` = Markdown preview (`:3023–3031`). No quick-open.

## Design (decided)

- **`files.quick_open`** — `⌘P` (TUI `ctrl+p`). A centered picker like VS Code's:
  - Empty query: recent files (01), current session's open tabs first.
  - Typing: fuzzy workspace results (Core search), highlighted matched characters, relative path muted.
  - Query starting with `/`, `~` or a drive path: path completion from `GET /api/fs/list` (folders end in `/`,
    `Tab` completes), any file on Core's machine (trusted client only; otherwise a one-line explanation).
  - `:N` suffix jumps to line N; `@` prefix is reserved for symbols (not built, shows "not yet").
  - `Enter` opens in the current group, `⌘Enter` to the side; folders inside the workspace reveal in the Files
    sidebar, outside it open in the system file manager (same rule as 04).
- **`palette.open`** — moves to `⌘⇧P` (TUI: `ctrl+shift+p`; keep `ctrl+p`'s old meaning reachable via the palette
  only). Settings stay reachable from it as today. Typing `>` in Quick Open switches to the palette (VS Code habit).
- **`editor.preview`** — `⌘K V`; still in the palette.
- Update the manifest text, `check_manifest.py` passes, keyboard docs updated.

**Done when:** paired screenshots of empty/recent, fuzzy and absolute-path states in both clients; tests for ranking
display, path completion, `:line`, folder routing; manifest check green.
