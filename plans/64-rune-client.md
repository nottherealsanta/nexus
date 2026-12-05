# 64 — Rune client: replacing NSH

**State: porting (decided 2026-12-05).** Started as an experiment: a Nexus client on
[Rune](https://github.com/anomalyco/rune) (a GPU-rendered Rust UI framework) with NSH as the reference. After
trying it the user decided that **Nexus moves from NSH to Rune**:

- Port NSH's features to `nexus-rune` first; switch the default launchers (`nexus web`, `nexus macos`,
  `nexus build`, then `nexus pwa` and `nexus ios`) once Rune covers NSH. Until then use `nexus rune web|macos`.
- Mobile (the phone PWA and iOS) moves to Rune too, within the mobile scope of plan 05.
- The TUI and Rune are the UI peers (AGENTS.md, the parity skill); `nexus-nsh` is frozen but kept and building.

## Port order

Each step lands in Rune (and the TUI when it is a shared change), with tests and a headless snapshot.

1. **Done 2026-12-05** (`src/panes.rs`): the session switcher (⌘K or the sidebar's search box; fuzzy titles plus
   `/api/search` message matches, Tab project/global, ↑↓ Enter Esc) in a rune-kit `Dialog`; the Files pane
   (`/api/project/{id}/files`, folders open in place, Git status letters) and the Git pane (`/api/project/{id}/git`:
   summary, group counts, changes by folder). Still to come with step 6: opening files and diffs in tabs, Git actions.
2. Model, agent and effort pickers in the composer; the starting-context header of a new session.
3. Settings (manifest-driven, `interface/manifest.toml`), command palette and the manifest keymap.
4. Queue and steer modes (Tab queue, Alt+Enter interrupt), pending-input editing, slash commands, pastes and images.
5. Timeline depth: older-page loading, folding user turns, sticky user header, child-session cards, diagnostics,
   tool detail capping (show all/raw), Mermaid.
6. Right sidebar (files, terminals, browser), splits and drag between groups, notifications, the Manager indicator.
7. Voice (dictation), recorder, usage popup, project add/remove/reorder on the rail.
8. Phone and iOS layouts (plan 05 scope), then switch the defaults and retire the NSH launch paths.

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

## Not ported yet

Everything in the port order above. Rune has no `check_manifest.py` coverage yet: commands, keys and settings are
hard-coded until step 3 reads `interface/manifest.toml`.
## Verified

- `cargo test` (reducer, rows grouping and footer, rail labels and counts, formats) passes; native debug build;
  `--realtime --snap` headless renders of a running and a finished session in light and dark, compared with an
  NSH screenshot of the same Core; the wasm build served by `nexus rune web` loads, streams, and switches projects
  from the rail (checked through its accessibility tree: the browser tool could not capture the canvas).

## Next step

Port order step 2. Reference numbers: the wasm is about 12.8 MB (4.6 MB gzip); a headless frame took about 2.6 ms
CPU at p50 on a ~1000-node timeline before the NSH layout.
