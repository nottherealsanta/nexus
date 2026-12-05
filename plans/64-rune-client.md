# 64 — Rune client experiment

**State: experimental build 2026-12-05.** Requested by the user: build a "rune" variant of Nexus with
[Rune](https://github.com/anomalyco/rune) (a GPU-rendered Rust UI framework), using NSH as the reference and
improving the design where useful, to see whether it is better. Launch with `nexus rune web` and `nexus rune macos`.

## What exists

- `nexus-rune/`: one Rust crate, built natively (macOS window) and to wasm (browser). Rune is pinned to `dev` rev
  `e071ec47` together with its `[patch.crates-io]` list; the toolchain is Rune's (`rust-toolchain.toml`, 1.99.1).
  `references/rune` (gitignored) is a checkout of Rune for its docs and its `scripts/web-build.sh`.
- `src/net.rs`: the Core contract NSH and the TUI use: `/api/info`, `/api/snapshot`, `/api/event` with durable
  cursors, backoff and resync. Native reads `daemon.json` (token to loopback only); the web build is same-origin and
  is served by the NSH host (`nexus-nsh/scripts/serve.mjs --static`), which adds the token.
- `src/model.rs`: a cut-down port of NSH's reducer (sessions, projects, status, messages, live deltas, approvals,
  questions), with unit tests.
- `src/app.rs` (state, sync glue, actions) and `src/ui.rs` (the view) reproduce NSH's desktop shell, drawn with
  plain Rune `row`/`col` (no rune-kit `SplitView`):
  - top bar (48 px): panel toggle, Sessions/Files/Git tabs, Record and right-panel placeholders, `window_drag`,
    after the macOS traffic lights (`titlebar_inset`);
  - project rail (40 px): `position` order without inactive projects, `projectLabels` initials, the four
    `projectCounts` corners (`*` past nine, a hairline when all are zero), label colours for
    current/active/quiet, a click selects the project or toggles the sidebar on the current one; usage, add and
    settings icons at the foot;
  - sessions sidebar (272 px, current project): New session, Search ⌘K box, rows with status slot (◆ / spinner /
    chat icon), `⌥ branch` from `GET /api/project/{id}/worktrees`, relative time and child count, Show archived;
  - tab strip: open sessions as tabs (status, title, ×), `+`, `⋯`; ⌘W closes, ⌘N opens the new-session view;
  - timeline (`src/rows.rs`, NSH's `buildStableRows`/`groupActivities`, with tests): user bands with
    `steer · #n · 09:40` meta, Markdown in NSH's prose sizes, runs of tools and thoughts folded into one activity
    row (`1 thought, 2 commands, 1 edit`; open and "Working" while running, last five members), verb icon rows
    with mono arguments that open to output or diff, `◇ Thought · preview` rows, and the turn footer from the
    `turns` summaries (`Claude Opus 5.5 · 0 tools · 352Ki · 4.9Ko · 0r · 100%c · 53s · 09:44`). Rows are memoised
    one by one; live deltas rebuild only the live rows;
  - composer card: NSH's placeholders, agent (agent colour) · model name and provider (`/api/model`) · effort,
    context use (`/api/session/{id}/context?summary=1`), mic, send or a stop square; the mono location line
    (`~/repos/nexus ⌥ branch`, `Working · 1m 10s`). Approvals and questions stay docked above it.
- `icons/`: NSH's SVGs that the client uses, with `stroke="currentColor"` (Rune draws a body naming `#000` as a
  colour icon, so it would not tint). `src/fmt.rs`: NSH's relative time, clock, duration and count formats.
- `NEXUS_RUNE_SESSION=<id>` (native) opens a given session first, for headless snapshots.

## Not done (deliberately, for an experiment)

Everything NSH has beyond the above: splits, settings, model/agent pickers, session search, the Files and Git
panes, the right sidebar, the starting-context header, the Manager, voice, images, slash commands, pending queue
editing, older-page loading, folding user turns, the sticky user header, inspector. This is **not** a TUI/NSH
peer and does not follow the parity rule; it is a throwaway comparison unless the user decides otherwise.

## Verified

- `cargo test` (reducer, rows grouping and footer, rail labels and counts, formats) passes; native debug build;
  `--realtime --snap` headless renders of a running and a finished session in light and dark, compared with an
  NSH screenshot of the same Core; the wasm build served by `nexus rune web` loads, streams, and switches projects
  from the rail (checked through its accessibility tree: the browser tool could not capture the canvas).

## Next step

The user tries both and decides whether Rune is better than NSH. Numbers to compare: the wasm is about 12.8 MB
(4.6 MB gzip); a headless frame took about 2.6 ms CPU at p50 on a ~1000-node timeline before this layout.
