# 66 — Ghostty terminal engine for Rune (and the TUI)

**Status: planning** (user request 2026-12-07: "for terminal, copy what opencode-rune is doing"). Nothing is
implemented. Reference clone: `references/opencode-rune` (commit `f52088d16`, MIT), not tracked in git; clone it with
`git clone https://github.com/anomalyco/opencode-rune references/opencode-rune`.

## 1. Goal

Replace the `vt100` crate in `nexus-rune` (and, if approved, `nexus-tui`) with **libghostty-vt** (Ghostty 1.4.0's
terminal core, MIT), as opencode-rune does, and port opencode-rune's Rune terminal grid. The terminal pane should run
full-screen TUI programs (vim, htop, `nexus` itself, other coding agents) correctly and quickly: Kitty keyboard
protocol, mouse, true colour, wide graphemes, OSC 8 links, find, a scrollbar and fast scrollback.

**Out of scope:** Core's PTY ownership and the HTTP/SSE terminal API (`docs/terminals.md`) do not change. The
in-app browser (CEF) is a separate plan. PsychoScript is not used (user, 2026-12-07).

## 2. What exists

| | Nexus today | opencode-rune |
|---|---|---|
| PTY | Core owns it; clients attach, read the versioned SSE stream (base64 bytes, `seq`, `gap` = RIS + replay), send sequenced input, control, resize | Server owns it; client talks WebSocket `/api/pty` |
| Emulator | `vt100 =0.18.1` in both clients (`nexus-rune/Cargo.toml:28`, `nexus-tui/Cargo.toml:30`, TUI uses a vendored copy) | `libghostty-vt` via FFI: `crates/terminal/src/{ffi,ffi_fns,core}.rs`, `VtCore` |
| Rune view | `nexus-rune/src/terminal.rs` (1286 lines: transport, `Screen`, line spans, key/mouse encoding, selection, tests) and `terminal_ui.rs` (163) | `features/terminal-surface/src/grid/{mod,rows,cell,pointer,edge}.rs`: memoized rows, glyph cache, box drawing, selection, scrollbar, cursor; plus `find.rs`, `links.rs`, `osc8.rs`, `paste.rs` |
| TUI view | `nexus-tui/src/terminal_{screen,panel,api}.rs` (256 + 354 + 178) | n/a |
| Features | colours/attrs, 5,000-row scrollback, click/drag selection, copy, selection → composer evidence, mouse reporting, bracketed paste, app-cursor keys, bells, gap notices | adds find, OSC 8 + detected links, Kitty keyboard, cursor shapes, underline styles, grapheme clusters, scrollbar, word/line selection, command marks |

opencode-rune's `crates/terminal` (5458 lines) mixes the emulator with OpenCode transport (`connection.rs`, `pty.rs`,
`persistent_pty*.rs`, `inbox.rs`, `publish.rs`, `opencode-kit`, `tungstenite`). `terminal-surface` (about 7,900
lines) depends on `opencode_ui` (palette, keymap, find), `opencode_kit` and `rune_knobs`. Neither is a drop-in
dependency: we take the emulator files and port the grid by hand.

opencode-rune pins Rune `08c30955`; we pin `e071ec47` (`nexus-rune/Cargo.toml:20`). We port against our pin and do
not bump Rune as part of this plan.

## 3. Design

```
Core PTY ──SSE (base64 bytes, seq)──▶ client transport (unchanged)
                                         │ bytes
                                         ▼
                                   nexus-vt::VtCore  (libghostty-vt)
                                         │ TerminalSnapshot (rows, cells, cursor, scrollbar, selection, find hits)
                         ┌───────────────┴───────────────┐
                         ▼                               ▼
                Rune grid (ported)               TUI ratatui widget
```

- **New crate `nexus-vt/`** (workspace root, beside `nexus-rune` and `nexus-tui`): the emulator only. It is taken from
  opencode-rune `crates/terminal`: `ffi.rs`, `ffi_fns.rs`, `core.rs`, `render_extract.rs`, `selection.rs`, `find.rs`,
  `input.rs`, `grapheme.rs`, `marks.rs`, `theme.rs`, `types.rs`, `build.rs`, `build_support.rs`. No Rune, no
  transport, no OpenCode crates, so both clients can use it. File headers credit opencode-rune and Ghostty; a
  `nexus-vt/NOTICE` carries both MIT licences.
- **Rune keeps its transport.** `terminal.rs` keeps attach, SSE parsing, `seq`/`gap` handling, sequenced input,
  control and resize, and their tests. The `vt100` `Screen` is replaced by `VtCore`. A `gap` frame still means
  "reset, then replay". Key and mouse encoding move to Ghostty's encoder (`input.rs`), which brings the Kitty keyboard
  protocol and the modes the program asked for.
- **Rune grid.** Port `grid/` (rows, cell, pointer, edge), `find.rs`, `links.rs`/`osc8.rs` and `paste.rs` into
  `nexus-rune/src/terminal_grid/`. Replace `opencode_ui` palette, keymap and find widgets with Nexus theme tokens,
  Nexus shortcuts and Nexus's existing find bar style. `terminal_ui.rs` keeps the toolbar (control, rename, copy,
  attach selection).
- **Threading.** opencode-rune feeds bytes on a worker thread natively and on the event loop in wasm. Start by
  feeding on the UI thread in both builds, as today. Move native feeding to a worker only if step 2 measurements show
  frame drops on bulk output (for example `cat` of a 50 MB file, `yes`).
- **Web (wasm).** opencode-rune's `build.rs` builds libghostty-vt for `wasm32-freestanding` and links it into the
  page's module. The Rune web, PWA and iOS hosts (`nexus web|pwa|ios`) must keep building. If wasm fails, it blocks
  the plan: we do not keep `vt100` for web only without the user's approval.
- **Phone.** The phone layout's terminal scope is unchanged ([05](05-mobile-and-design.md#mobile-scope)). New desktop
  affordances (find, scrollbar dragging) do not add phone surfaces.

### Build toolchain

On a cold cache, `build.rs` downloads Zig 0.17.0 and the Ghostty 1.4.0 source (both SHA-256 verified) and builds a
static `ReleaseFast` library (time not yet measured; step 1 records it). It caches the library per machine, so later builds do no download and
run no Zig. `GHOSTTY_VT_LIB=/path/libghostty-vt.a` skips all of that (offline). Changes for Nexus:

- cache under `~/.cache/nexus/ghostty-vt/<key>/` (opencode-rune uses `~/.cache/seer/...`);
- `nexus check` and `nexus macos|web|build` warm the cache before the first build and say so ("building libghostty-vt
  once");
- document Zig and the override in `docs/development.md`.

## 4. TUI parity

The AGENTS.md rule: TUI and Rune are peers. What changes for users:

| Feature | Rune after this plan | TUI |
|---|---|---|
| Correct emulation (Kitty keys, graphemes, modes) | yes | yes, if the TUI also moves to `nexus-vt` (step 5, recommended) |
| Find in terminal | find bar | same shortcut, the TUI's find line |
| Links (OSC 8 and detected URLs) | Cmd-click opens | Ctrl-click / `o` on selection opens |
| Scrollbar | drawn, draggable | thin scroll indicator (already TUI style) |
| Word/line selection | double/triple click | double/triple click where the host terminal reports it |
| Cursor shapes, underline styles | drawn | mapped to the nearest ratatui style |

Any row the TUI cannot match needs the user's approval and a [porting ledger](../docs/porting-ledger.md) row before it
lands.

## 5. Steps

Each step lands as its own commit with its checks.

1. **Spike: `nexus-vt` builds.** Create `nexus-vt/` from the files in §3, strip the OpenCode transport, rename the
   cache path. Unit tests: feed known byte streams (colours, wide chars, alt screen, RIS, scrollback) and assert
   snapshots. Build for `aarch64-apple-darwin` and `wasm32-unknown-unknown`.
   *Accept:* `cargo test -p nexus-vt` passes; the wasm build links; cold build time and the library size are recorded
   here.
2. **Rune emulator swap.** Replace `vt100` in `nexus-rune/src/terminal.rs` with `VtCore`, keep today's line-span
   drawing temporarily, and switch key/mouse encoding to Ghostty's. Port the existing emulator tests to `VtCore`;
   transport tests stay unchanged.
   *Accept:* `nexus-rune` unit tests and `tests/terminal_smoke.rs` pass; `nexus web` and `nexus macos` show a
   working terminal; vim, htop, `less` and `nexus` (the TUI) run in it; bulk output timing measured against `vt100`.
3. **Rune grid.** Port the grid (rows, cells, glyph cache, box drawing, cursor shapes, selection with word/line,
   scrollbar) against our Rune pin.
   *Accept:* screenshots from `interface/scenarios/terminal-dock.json` and `terminal-evidence.json` (native and
   web) look right in dark and light themes; selection → composer evidence still works.
4. **Find, links, paste.** Port `find.rs`, `links.rs`/`osc8.rs` and `paste.rs`; add shortcuts to the interface
   manifest so `interface/check_manifest.py` covers them.
   *Accept:* find highlights and steps through hits in scrollback; OSC 8 and plain URLs open; multi-line paste uses
   bracketed paste when the program asked for it.
5. **TUI on `nexus-vt`** (recommended; needs the user's go-ahead). Replace the vendored `vt100` in
   `nexus-tui/src/terminal_screen.rs`, render `TerminalSnapshot` with ratatui, add find and links per §4, and delete
   `nexus-tui/vendor/vt100`.
   *Accept:* TUI terminal tests pass; TUI screenshots (nexus-tui-screenshots skill) match the Rune behaviour in §4.
6. **Cleanup and docs.** Remove `vt100` from `nexus-rune`; update `docs/terminals.md` (client emulator),
   `docs/development.md` (Zig, cache, `GHOSTTY_VT_LIB`), this file and `plans/README.md`.
   *Accept:* `nexus check` passes from a cold cache and from a warm one.

## 6. Risks

- **Rune API drift** between `08c30955` and `e071ec47`: the grid is ported by hand, not copied. Budget for it in step 3.
- **Wasm:** libghostty-vt on `wasm32` is used by opencode-rune but not yet built here; step 1 proves it.
- **Zig download in builds:** first build needs network or `GHOSTTY_VT_LIB`. CI is deferred (README rules), so this
  affects local machines only for now.
- **Core's checkpoint** (`nexus-core/nexus/terminals.py:252`, pyte text snapshot for diagnostics and the model) keeps
  using pyte; what the model sees may differ slightly from what Ghostty draws for exotic sequences. Not changed here.

## 7. Open questions for the user

1. Move the TUI to `nexus-vt` too (step 5)? Recommended: one emulator, identical behaviour in both clients.
2. Acceptable that the first build on a machine downloads Zig and Ghostty and builds them once (cached afterwards)?
