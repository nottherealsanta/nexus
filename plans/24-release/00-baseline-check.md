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

## Return

Prime sha checked, the command and its final summary lines, list of fixes (commit hashes), list of flakes.
