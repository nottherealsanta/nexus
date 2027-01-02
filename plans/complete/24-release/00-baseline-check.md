# 00 — Baseline: a green `nexus check` on main

**Parallel with:** 01. **Blocks:** merging 02, 03, 05.

## Why

The last fixes (Core tests + ruff `ff6cd31d`, `976817b9`; TUI clippy/rustfmt tui `f8083da`; Rune test flakes rune
`aa05571`, `71caa66`; markdown links `744b381d`) were never confirmed by one full `scripts/nexus check` run. The run
was stopped mid-way.

## Do

1. On an otherwise idle machine (under heavy load Core's `loop-blocked` teardown instrumentation intermittently fails
   passing Core tests), from Prime `main`: `scripts/nexus check`. Also `nexus components status`.
2. For each failure: rerun the single test alone. If it passes alone and fails only under load, record it as a flake
   in this file with the test id (do not fix). If it fails alone, fix it in the owning repo (component first, then
   pin). Fixes only; no refactors.
3. Repeat until one full run is green (or only recorded load flakes remain).

## Done when

- One full `scripts/nexus check` run output with exit 0 is recorded here (date, Prime sha, duration).
- Every fix is merged to `main` / component `origin/main` and pinned.

## Result (2026-12-20)

- Prime sha: `bad3126d` (`main`), working tree clean except the intentional `nexus-voice` checkout difference
  (pin `1faf106` matches clients' Cargo revs).
- Command: `scripts/nexus check`
- Duration: 769 s (12m49s), started 1797769447, finished 1797770216.
- Exit code: 0. Green on the first full run; no fixes, no flakes.
- Final summary lines:
  - `✓ checked nexus-nsh-native (200ms, 1 warning: -v shows it)`
  - `✓ built the Rust crate nexus-nsh-native (280ms)`
  - `ℹ tests 17 / pass 17 / fail 0` (NSH host, last test block)
  - `EXIT:0`
- `nexus components status`: all clean at pins; `nexus-voice` `clean,moved` (checkout `200d0e512`, pin `1faf10640`,
  intentional); Cargo pins of the shared crates match Prime.

## Return

Prime sha checked, the command and its final summary lines, list of fixes (commit hashes), list of flakes.
