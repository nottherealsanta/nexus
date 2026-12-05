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
- `src/app.rs`: the UI. Projects and sessions in a rune-kit sidebar; the session timeline (Markdown, reasoning,
  tool rows that open to arguments, output and diffs; running sub agents); approvals and questions docked above
  the composer; Enter sends (steers while busy), Esc stops, ⌘N new session, ⌘B sidebar. Colours are
  `interface/theme.toml`'s, light and dark following the system.

## Not done (deliberately, for an experiment)

Everything NSH has beyond the above: tabs and splits, settings, model/agent pickers, the starting-context
header, the right sidebar (files, git, terminals), search, the Manager, voice, images, slash commands, pending
queue editing, older-page loading, inspector. This is **not** a TUI/NSH peer and does not follow the parity rule;
it is a throwaway comparison unless the user decides otherwise.

## Verified

- `cargo test` (reducer) passes; native debug/release builds; `--realtime --snap` headless render of a live
  session; the wasm build served by `nexus rune web` loads in Chromium without errors and streams a live session.

## Next step

The user tries both and decides whether Rune is better than NSH. Numbers to compare: the wasm is about 12.7 MB
(4.6 MB gzip); a headless frame takes about 2.6 ms CPU at p50 on a ~1000-node timeline.
