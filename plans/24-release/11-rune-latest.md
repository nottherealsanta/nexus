# 11 — Move nexus-rune onto the latest rune framework build

**Wave A** (with 00 and 01). Wave-B branches in `nexus-rune` (02, 03/04, 05) rebase onto it before they merge.
User request (2026-12-20): "maybe we need to be on their latest build".

## Current state

- `nexus-rune/Cargo.toml` pins every rune crate (`rune`, `rune-kit`, `rune-notify`, `rune-media`, … — 13 lines) to
  `https://github.com/anomalyco/rune` rev `e071ec472` (2026-12-05). Only `nexus-rune` depends on rune (the TUI and
  NSH do not).
- Upstream HEAD on 2026-12-20: `0e5f8f964` — **4 583 commits** newer; mostly perf and refactors (crates were split:
  e.g. the macOS IME moved from `crates/rune/src/platform/ime/macos.rs` to `crates/rune-host/src/platform/ime/macos.rs`),
  plus features we want (`El::autofill`, mobile autofill #4234, FindBar autofill #9877). About 49 commit subjects
  mention break/`!:` — expect API changes. Upstream keeps notes in `changelog/unreleased/*.md` (read them for
  migrations).

## Do

1. In a nexus-rune worktree/branch: bump all rune crates to the newest upstream commit that builds (one rev for all;
   record it). Fix compile errors with the smallest changes, following `changelog/unreleased` notes. No feature
   work, no restyling.
2. `cargo test` in nexus-rune; fix breakages that come from the bump only.
3. Visual regression: capture the standard Rune shots before and after (`--snap`, dark + light, desktop 1440×900 and
   a phone size; same scenarios as design pass 2, see `.agents/skills/nexus-ui-parity/SKILL.md`) and compare. Any
   visible difference is either fixed or listed for the user with the before/after pair.
4. Smoke the real builds: `nexus macos` and `nexus web` (scratch `NEXUS10_HOME` under `/private/tmp`): typing, IME,
   paste, scrolling, the Manager dot field, terminal dock, browser tab. `nexus ios` and the PWA build must still
   build.
5. Check the macOS "Fill code … From Messages" AutoFill banner (macOS offers an SMS one-time code over the
   focused composer; seen only in the Nexus app). The user expects the update to remove it (step 10 was dropped for
   this reason). With a code SMS received, focus the composer in `nexus macos` and record here whether it still
   appears. Note: upstream's `El::autofill(Autofill::Off)` exists but its macOS host had no AutoFill mapping on
   2026-12-20 — if the banner persists, set `.autofill(Autofill::Off)` on the composer anyway and report to the user
   rather than starting an upstream fix.
6. Merge to nexus-rune `origin/main`, bump the Prime pin, tell the owners of open nexus-rune branches to rebase.

If the newest upstream needs more than a contained migration (e.g. a large API redesign of `El`/layout used across
the client), stop after step 1's assessment and report: the newest rev that builds with small changes, and what the
rest would cost. The user decides whether to go all the way.

## Done when

- nexus-rune builds and `cargo test` is green on the new rev; before/after screenshot pairs reviewed with no
  unexplained differences; macOS/web smoke checked; iOS/PWA build.
- Merged and pinned; the rev and date recorded here.
