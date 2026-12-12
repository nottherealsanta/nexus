# 66 — Ghostty terminal engine for Rune (and the TUI)

**Status: done 2026-12-07** (user request 2026-12-07: "for terminal, copy what opencode-rune is doing").
`nexus-vt/`, `nexus-rune/` and `nexus-tui` use libghostty-vt and are covered by `nexus check`;
the remaining follow-ups are listed under the step 6 result. Reference clone: `references/opencode-rune` (commit `f52088d16`, MIT), not tracked in git; clone it with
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
- **Phone.** The phone layout's terminal scope is unchanged ([05](../05-mobile-and-design.md#mobile-scope)). New desktop
  affordances (find, scrollbar dragging) do not add phone surfaces.

### Build toolchain: prebuilt first, Zig only as a fallback

libghostty-vt is published as its own release, separate from Ghostty, at
`https://release.files.ghostty.org/libghostty-vt/<version>/`. Each release has `SHA256SUMS` signed with minisign
([lib.ghostty.org/vt/installing.html](https://lib.ghostty.org/vt/installing.html)). It includes **prebuilt static
libraries for macOS (arm64, x86_64) and iOS in an XCFramework**, Windows zips and standalone `.wasm` modules.
There are no Linux prebuilts. The crates.io crate `ghostty-vt-sys` (Apache-2.0, from gpui-cn) already downloads that
XCFramework on macOS/iOS, checks its SHA-256 against a lock file, and needs **no Zig**. Other targets build from source
with Zig 0.17. opencode-rune instead always builds from the Ghostty 1.4.0 source with Zig (cached in
`~/.cache/seer/`).

Nexus's `build.rs` resolves the library in this order:

1. `GHOSTTY_VT_LIB=/path/libghostty-vt.a`, an offline override;
2. the machine cache `~/.cache/nexus/ghostty-vt/<key>/`;
3. **macOS and iOS:** download the pinned official XCFramework, verify it against a SHA-256 checked into the repo,
   and cache it. No Zig.
4. **`wasm32-unknown-unknown` and Linux:** download a **Nexus-built prebuilt** (a static archive built with Zig
   from the same pinned release and published as a Nexus GitHub release asset, SHA-256 pinned in the repo). The
   official `.wasm` is a standalone module and cannot be linked into the Rune wasm binary, so we publish our own
   `wasm32` archive.
5. Fall back to building from source with Zig 0.17 (download verified, as opencode-rune does). Only Nexus
   maintainers producing the prebuilts in step 4 normally reach this.

The result: on the Mac, `nexus macos|web|check` need no Zig. The one exception is the first build of the web
bundle before a Nexus wasm prebuilt exists. A script, `nexus-vt/scripts/build-prebuilts.sh`, produces and uploads
the step 4 archives when the pin changes.

**Version:** we pin a standalone `vt-X.Y.Z` release, not Ghostty 1.4.0's source as opencode-rune does. Step 1
checks that opencode-rune's `ffi.rs` matches the pinned release's C API (see `ghostty-vt-sys`'s generated
`bindings.rs` for comparison). We either use `ghostty-vt-sys` as the dependency or keep our own `ffi.rs`. Step 1
decides which, based on API fit and how much each one's `build.rs` does what we need.

Document the order and the override in `docs/development.md`.

## 4. TUI parity

The AGENTS.md rule: TUI and Rune are peers. What changes for users:

| Feature | Rune after this plan | TUI |
|---|---|---|
| Correct emulation (Kitty keys, graphemes, modes) | yes | yes: the TUI moves to `nexus-vt` too (step 5, user decision 2026-12-07) |
| Find in terminal | find bar | same shortcut, the TUI's find line |
| Links (OSC 8 and detected URLs) | Cmd-click opens | Ctrl-click / `o` on selection opens |
| Scrollbar | drawn, draggable | thin scroll indicator (already TUI style) |
| Word/line selection | double/triple click | double/triple click where the host terminal reports it |
| Cursor shapes, underline styles | drawn | mapped to the nearest ratatui style |

Any row the TUI cannot match needs the user's approval and a [porting ledger](../../docs/porting-ledger.md) row before it
lands.

## 5. Steps

Each step lands as its own commit with its checks.

1. **Spike: `nexus-vt` builds.** Create `nexus-vt/` from the files in §3, strip the OpenCode transport, implement
   the library lookup in §3 (official XCFramework on macOS), and choose between `ghostty-vt-sys` and our own
   `ffi.rs`. Unit tests: feed known byte streams (colours, wide chars, alt screen, RIS, scrollback) and assert
   snapshots. Build for `aarch64-apple-darwin` and `wasm32-unknown-unknown` (Zig fallback the first time), then
   publish the first wasm/Linux prebuilts.
   *Accept:* `cargo test -p nexus-vt` passes on a Mac with no Zig on PATH; the wasm build links from the Nexus
   prebuilt; library sizes and the Zig fallback build time are recorded here.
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
5. **TUI on `nexus-vt`** (user decision 2026-12-07: one emulator for both clients). Replace the vendored `vt100` in
   `nexus-tui/src/terminal_screen.rs`, render `TerminalSnapshot` with ratatui, add find and links per §4, and delete
   `nexus-tui/vendor/vt100`.
   *Accept:* TUI terminal tests pass; TUI screenshots (nexus-tui-screenshots skill) match the Rune behaviour in §4.
6. **Cleanup and docs.** Remove `vt100` from `nexus-rune`; update `docs/terminals.md` (client emulator),
   `docs/development.md` (Zig, cache, `GHOSTTY_VT_LIB`), this file and `plans/README.md`.
   *Accept:* `nexus check` passes on a Mac with no Zig, with a cold cache and with a warm one.

### Step 1 result (2026-12-07)

**Pin:** libghostty-vt `vt-1.0.2`, the latest standalone release. XCFramework
SHA-256 `15477209ce86ad1c944f217e925c84acf796ecc51aba7a935aaa1a7769890bd6`;
source tarball `1dcafa8a3357f3a6bbf4f2696e61de611400c5469518716793dfffd35f008b3e`;
dependency tarball `c56156dbea82fdf71f13bf0d704cdf4393b6a04208d7f9691e0d7f60c7f9ca4d`.

**FFI decision: keep our own `ffi.rs` and `build.rs`, not `ghostty-vt-sys`.**
The crate `ghostty-vt-sys` 0.9.0 is well built and has a SHA-locked XCFramework
download, but it pins `vt-1.0.1`, while the decision here is the latest `vt-1.0.2`.
Its generated bindings also use the new C names (`ghostty_key_encoder_set`,
`GhosttyStyle { flags }`, sized-struct rules), which would mean changing the
ported emulator anyway. Owning the small FFI file lets the emulator stay close to
opencode-rune's code and lets `build.rs` implement Nexus's exact lookup order and
cache. Ghostty 1.4.0's ABI is *not* compatible with `vt-1.0.2`: terminal option
and data ids moved, `GhosttyStyle` changed from bool fields to a flags word,
`GhosttyGridRef`/`GhosttySelection` lost their `size` fields, formatter options
moved from a struct to `ghostty_formatter_set`, and the search select options
became `ghostty_search_select_next/prev`. `ffi.rs` was updated from the release
headers; the ported modules keep thin `setopt`/UTF-8 wrappers.

**Sizes:** macOS arm64+x86_64 static archive 26,928,272 bytes (26 MB); official
XCFramework zip 15 MB. Zig-built archives: wasm32 7,283,830 bytes (6.9 MB),
x86_64 Linux 22,483,544 bytes (21 MB), aarch64 Linux 22,490,514 bytes (21 MB).
Their SHA-256s are pinned in `build.rs` and were published as the prerelease
`nexus-vt-prebuilt-1.0.2`
(https://github.com/nottherealsanta/nexus/releases/tag/nexus-vt-prebuilt-1.0.2):
`6b89dd297974437c3ea76376018f2a044575dfc9f9c57ced7be7224fd35438d3`,
`02572a9720b10cafa5971028549985542aa9d1967f9ef5bf1b34b013f08246ed`,
`484a2ff9267f0bad4c8fa2eb20b5edadd06291c150b459e3a25a0b555436ffed`.
`nexus-vt/scripts/build-prebuilts.sh` reproduces them; `--upload` publishes or
replaces the release assets with `gh`.

**Tests/checks:** `cargo test` in `nexus-vt` (11 unit tests: SGR 16/256/truecolor,
wide chars and emoji graphemes, alt screen, RIS, scrollback, cursor, resize,
selection, key and mouse encoding). Cold macOS cache: 3.25 s including the
XCFramework download; warm: 0.07 s. `GHOSTTY_VT_LIB` override verified. Zig
fallback: first wasm build (including Rust deps and the Zig download) 1 m 33 s;
warm Zig wasm rebuild 29.6 s; Linux x86_64 46.5 s; Linux aarch64 54.8 s. All with
no Zig on `PATH` before the build.

**Wasm:** `wasm32-unknown-unknown` links from the published Nexus prebuilt.
Verified with `~/.cache/nexus/ghostty-vt` removed, no cached Zig and no Zig on
`PATH`: the build downloaded the asset, checked its SHA-256 and finished in
1.91 s without invoking the fallback. The official `.wasm` is a standalone
module and is not used.

### Step 2 result (2026-12-07)

**Swap:** `nexus-rune` now uses `nexus-vt` (`VtCore`) instead of `vt100` in both native macOS and wasm32 (`nexus build` / `dist/app_bg.wasm`: 17,831,491 bytes raw, 6,224,376 bytes gzip). Adapters live in `nexus-rune/src/terminal_vt.rs` (Nexus `TerminalTheme` derived from `nexus-rune/src/theme.rs` tokens for dark/light, `TerminalSnapshot` → `Line`/`Span` translation, `KeyEvent` → `KeyInput`, `Drag`/`WheelEvent` → `MouseInput`, `encode_paste`). Device-query replies (`take_pty_writes()`) are sent back to Core over the existing sequenced input path (`send_input`). `vt100` was removed from `nexus-rune/Cargo.toml`.

**Bulk throughput (50 MB mixed SGR, release, 120×40, 5,000-row scrollback):**
- `VtCore` (`nexus-vt` / `libghostty-vt`): **0.186 s (268.7 MB/s)**
- `vt100 0.18.1`: **1.393 s (35.9 MB/s)** (~7.5× faster)

**Notes for step 3 (grid port):**
- `TerminalRow` already provides `cells`, `bg_spans`, `wrapped`, `content_hash`, and `id` for memoized row rendering.
- Today's `lines()` span adapter collapses cursor shape (`Bar`/`Block`/`Underline`/`HollowBlock`), underline styles, and selection alpha into flat spans; step 3's grid will draw those directly from `TerminalSnapshot`.
- Live interactive runs of `vim`, `htop`, `less`, and `nexus` TUI inside a user-controlled Rune terminal tab were not exercised directly (agents do not attach as terminal controller per `docs/terminals.md`); PTY-captured `vim`/`less` alt-screen sequences and `terminal_smoke.rs` were verified instead.

### Step 3 result (2026-12-07)

**Grid:** `nexus-rune/src/terminal_grid/` replaces the line-span renderer: `mod.rs` (pane, cursor
shapes, scrollbar), `rows.rs` (per-row `rune::GridRow` cache, spans, selection and background
fills, pinned wide/emoji cells) and `draw.rs` (box drawing, blocks, braille, powerline and
underline geometry ported from opencode-rune `features/terminal-surface/src/draw.rs`). Memoized
rows are keyed by the `TerminalRow` id + content hash + cell size + dark/light; unchanged rows
hand back the same `Rc<GridRow>`, so Rune reuses their shaped layout, painted instances and glyph
atlas pages. Every art cell's horizontal edges snap to whole device pixels, so adjacent full
blocks form one seamless bar and box strokes align with their corners. Nexus theme tokens replace the OpenCode palette; selected cells use Rune's shared `selection` token (`#2c2824`
dark, `#e8d0b9` light) and every background/selection fill is clamped to the row's cells, so a
full-line selection stops at the grid's right edge. Cursor shapes follow the pane's real
element focus (`Term` tracks `on_focus_change`), not the group's active tab, so an unfocused
terminal is hollow. The scrollbar draws a track and thumb and drags with `ScrollOp::Row`.
`terminal_ui.rs` now mounts the grid; the old `lines()` adapter remains only for its unit tests.

**Resize fix:** `set_fit` no longer skips the Core resize when the local `VtCore` has already been
resized to the fit; it sent no `POST /resize` before, leaving Core's PTY at its initial 80×24.
Now the PTY follows the pane (verified against the fake Core: `resize (19, 154)`).

**Perf (200×60 full screen, debug build, row-build only; paint is Rune's cached grid):** first
frame 4.70 ms; a frame with nothing changed 27.97 µs (memoized rows); a frame where one row
changed 0.10 ms plus 0.01 ms snapshot. Full native run: frame CPU p50 0.43 ms, p95 1.03 ms, 0
frames over 16.67 ms in 600.

**Checks:** `cargo test` in `nexus-rune` (all lib + integration, including `terminal_smoke`),
clippy clean for the touched files, native build and `./scripts/nexus build` (wasm
17,853,399 bytes raw, 6,231,320 gzip) pass. Screenshots against a fake Core:
`/tmp/rune-terminal-{dark,light}.png` (native), `/tmp/rune-terminal-web-{dark,light}.png`
(web), and `/tmp/rune-terminal-scrollbar-dark.png` (scrollbar dragged through history), all
inspected: box lines meet without gaps, all underline styles draw, block cursor, selection
highlight and scrollbar are visible in both themes.

**Notes for step 4:** find hits can be drawn as absolute fills in `terminal_grid::screen` (the
snapshot already carries `find`); links need hover spans and the existing `hyperlink_at`; the
grid's `rune::grid` element is the stable key (`terminal-grid`) for pointer hit tests. Edge
auto-scroll while selecting past the top/bottom is not implemented yet (the reference has
`grid/edge.rs`). Live interactive `vim`/`htop`/`less` under a user controller and wasm-terminal
selection were not exercised beyond the fake Core/unit paths; the wasm screenshots were captured
in Chrome with real pointer events.

### Step 4 result (2026-12-07)

**Find:** `Screen::find`/`find_step` wrap libghostty-vt's search, which covers the scrollback,
follows output, reflows and selects the newest match first; stepping scrolls the selected match
into view. `Term.find` holds the query, `terminal_ui` mounts Nexus's shared `rune_kit::FindBar`
between the toolbar and the grid, and `terminal_grid::screen` paints every visible hit as an
absolute fill (`accent` at 22%, the selected hit at 55%). The bar reports `n of total`, Enter /
Next steps toward older output, Shift+Enter / Previous toward newer, and Esc closes it (the grid
also closes it when focused). A short single-line selection seeds the query.

**Shortcuts:** `terminal.find` in the interface manifest is `ctrl+shift+f` for both clients
(`terminal` key context), with `cmd+f` as Rune's macOS alias. Ctrl+F stays with vim, less and
shells; the TUI will use the same Ctrl+Shift+F binding for its find line in step 5. Find stepping
uses the find bar's Enter/Shift+Enter rather than extra global chords, so no shell key is taken.

**Links:** `terminal_grid/links.rs` ports URL detection from opencode-rune `links.rs` (soft-wrap
joining, balanced trailing brackets, trailing punctuation dropped) and OSC 8 runs.
`VtCore::hyperlink_at` supplies an OSC 8 target; plain `http(s)://` and `file://` URLs are
detected from cells. Cmd-click opens through `Tx::open_url` (the path Markdown links already use).
Pointer moves set `Term.hover_link`; the grid draws an `accent` underline and the pane shows the
pointer cursor. OSC 8 confirmation (`osc8.rs`) and file-reference opening are not ported; the
step's scope was OSC 8 plus plain URL opening, and Cmd-click is the explicit user action.

**Paste:** `terminal_grid/paste.rs` ports opencode-rune's `judge`/`without_last_break` rules:
bracketed paste is sent as the program asked (`VtCore::encode_paste`), the paste-end sequence
always asks, and an unbracketed paste with more than one line, `VtCore::is_paste_safe` failure or
control bytes asks through the shared Confirm dialog with a bounded preview; sending then drops
the last break so the shell waits for Enter.

**Checks:** `cargo test` in `nexus-rune` (all suites, including `terminal_smoke`), clippy clean
for the touched files, native `cargo build`, `./scripts/nexus build` (wasm 17,874,522 bytes raw,
6,240,874 gzip) and `python3 interface/check_manifest.py` (253 commands) pass. Tests cover find
stepping through scrollback, URL/OSC 8 detection and paste judging.
Screenshots against the fake Core: `/tmp/rune-terminal-find-{dark,light}.png` (native) and
`/tmp/rune-terminal-find-web-{dark,light}.png` (web), all inspected: the find bar, selected and
other hit highlights and the hovered OSC 8 underline show in both themes, and Cmd-click on the
OSC 8 label opened `https://example.com/release` in the web capture. Edge auto-scroll while
dragging a selection past the pane is still not implemented; live interactive programs and
phone are unchanged.

### Step 5a result (2026-12-07)

**Emulator swap:** `nexus-tui` now depends on `nexus-vt` and `terminal_screen.rs` wraps
`VtCore` (cached `Arc<TerminalSnapshot>`), rendering rows/cells to ratatui with theme colours and
attributes, wide-spacer tails skipped, the block cursor, a thin scroll indicator above the live
screen, and selection filled with `interactive.selection`. Keys and mouse events map through
`nexus-vt`'s encoder (application cursor, Kitty keyboard and the program's mouse mode/encoding);
replies from `take_pty_writes()` go out on the sequenced input path. The emulator palette is built
from the TUI theme tokens for dark/light and synced on theme changes. Gap frames still mean
reset + replay. `vt100` and `nexus-tui/vendor/vt100` are deleted.

`nexus-vt` gained one fix: scrolling marks the snapshot dirty so rows that scrolled off while
dirty are re-extracted instead of replaying a stale cached row (the TUI scrollback test exposed
blank top rows).

**Checks:** `cargo test` in `nexus-tui` (all suites), `cargo clippy --all-targets` clean for the
touched files and `python3 interface/check_manifest.py` pass. Screenshots
`/tmp/tui-terminal-shots/terminal-selection-{dark,light}.png` show ANSI colours, 256-colour
backgrounds, box drawing and a multi-row selection in both themes.

### Step 5b result (2026-12-07)

**Find:** `terminal.find` (Ctrl+Shift+F, `terminal` key context) opens the TUI find line above
the screen, seeded by a short single-line selection. The query runs `VtCore::find`, Enter steps
to the next older match and Shift+Enter to the newer one (both scroll the hit into view), Esc
closes and clears the hits. The line reports `n of m`; all visible hits are filled with the theme
accent (22%, the selected hit 55%). Opening find reserves one screen row and resizes the PTY by
that row, as Rune's bar does.

**Links:** `terminal_links.rs` ports Rune's `links.rs` URL detection (soft-wrap joining, balanced
brackets, trailing punctuation dropped) and OSC 8 runs. Ctrl-click opens the cell's
`hyperlink_at` URI or a detected `http(s)://`/`file://` address through `Effect::OpenUrl`; `o`
with a terminal selection opens the first URL in it. Bare-motion hover underlines the link run;
hosts that do not report motion simply never send the `Moved` event.

**Paste:** `terminal_paste.rs` ports Rune's `judge`/`without_last_break`/`question` rules.
Bracketed paste goes through `VtCore::encode_paste`; an unbracketed multi-line, unsafe or
control-bearing paste asks in the TUI's existing confirm dialog with the bounded picture, then
sends without the last break. The paste-end sequence always asks.

**Word/line selection:** double- and triple-click are timed from crossterm's button events and
select the word or full row in the rendered screen; the existing copy/evidence path handles the
result.

**Checks:** `cargo test` in `nexus-tui` (all suites), `cargo clippy --all-targets` clean and
`python3 interface/check_manifest.py` pass. Screenshots
`/tmp/tui-terminal-shots/terminal-find-{dark,light}.png` show the find line, hit count and all
three hits clearly visible (non-selected 32%, selected 55%); numbering starts at the newest,
bottom-most match in both clients. The box-drawing "open right side" in the 5a shot was
the fed content (a 5-cell `│A│B│` row under a 9-cell border), not a renderer fault; a render test
asserts every box cell, and `/tmp/tui-terminal-shots/terminal-box-dark.png` is the clean feed.

### Step 6 result (2026-12-07)

**Cleanup:** no `vt100` dependency or source use remains in `nexus-rune`, `nexus-tui` or the
Cargo lockfiles; remaining mentions are history in this plan, plan 64 and unrelated `TERM=vt100`
detection. The stale `vt100` doc comment in `nexus-rune/src/terminal.rs` now says `nexus-vt`.

**`nexus check`:** the script now runs `nexus-vt`'s `cargo test`, `cargo clippy --all-targets --
-D warnings` and `cargo fmt --check` in `check`, `cargo test` in `test`, and `cargo fmt` in `fmt`,
beside the TUI, Mermaid and annotation crates.

**Docs:** `docs/terminals.md` names `nexus-vt`/libghostty-vt as both clients' emulator and keeps
Core's pyte checkpoint caveat; `docs/development.md` documents the prebuilt-first lookup,
`GHOSTTY_VT_LIB`, machine/Zig caches, `nexus-vt/scripts/build-prebuilts.sh --upload` and Zig only
as the fallback.

**Checks:** cold (`~/.cache/nexus/ghostty-vt` removed and `cargo clean -p nexus-vt`, no Zig on
`PATH`): the `nexus-vt` check sequence passed, extracting the official macOS XCFramework from the
pinned download. Warm: the same sequence passed. The full `./scripts/nexus check` does not reach
the Rust sections on this tree because of two unrelated, pre-existing Core failures: cold it
stops at `ruff I001` in `nexus-core/nexus/claude_usage.py` (import order `struct`), warm it stops
at the Core pytest teardown of
`tests/test_mutations.py::test_a_crash_between_acceptance_and_task_creation_replays_visibly`
(event loop blocked 631 ms in `doctor.source_fingerprint`). Not fixed here.

**Remaining follow-ups:** the user's live check of vim, htop, `less` and `nexus` in the terminal;
edge auto-scroll while drag-selecting past the pane; OSC 8 mismatch confirmation; file-reference
opening.

## 6. Risks

- **Rune API drift** between `08c30955` and `e071ec47`: the grid is ported by hand, not copied. Budget for it in step 3.
- **Wasm:** libghostty-vt on `wasm32` is used by opencode-rune but not yet built here; step 1 proves it.
- **Prebuilt hosting:** the wasm/Linux archives are Nexus release assets that someone has to rebuild when the pin
  changes. CI is deferred (README rules), so the script runs by hand.
- **C API fit:** opencode-rune targets Ghostty 1.4.0's source; the standalone `vt-X.Y.Z` releases may differ
  slightly. Step 1 checks this.
- **Core's checkpoint** (`nexus-core/nexus/terminals.py:252`, pyte text snapshot for diagnostics and the model) keeps
  using pyte; what the model sees may differ slightly from what Ghostty draws for exotic sequences. Not changed here.

## 7. Decisions

| Date | Decision |
|---|---|
| 2026-12-07 | One emulator: Rune and the TUI both use `nexus-vt` (user). |
| 2026-12-07 | No Zig for normal builds: official prebuilt on macOS/iOS, Nexus-published prebuilts for wasm/Linux, Zig only as the fallback (user asked "can't we build and ship it").
