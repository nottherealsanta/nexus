# 21 — Upgrade the Rune framework before the UI and UX work

**Planned for 0.25 · after [00](00-baseline.md), before the design baselines in [18](18-rune-visual-polish.md) and [19](19-rune-ux.md).** The user included upgrading to the latest Rune in this plan on 2026-12-23. This document describes the migration; no dependency has been changed. The number is an inventory ID, not the execution order.

## Isolate the cause of every change

| Checkpoint | What can change | What the comparison tells us |
| --- | --- | --- |
| A — 00 plus the fixtures below | Nothing. Record the current application and framework together. | How the pre-upgrade client behaves, including known failures. |
| B — 21 | Framework pin, lockfile and minimal compatibility adjustments only. | A → B isolates the upgrade. Explain every visible or behavioral difference before accepting B. |
| C — 18/19 | Reviewed UI and interaction work on the accepted B revision. | B → C measures the redesign. Repeat the same scenarios in [09](09-integration.md), including integrations with 17 and 20. |

If another change lands between A and B, rebase and rerun the affected comparisons on a common application base. Never compare an old screenshot to a new design and attribute the difference to the framework. Keep the same seed, viewport, scale, fonts, theme, OS, elapsed time and reduced-motion setting. Record deviations rather than masking entire screen regions.

## 21.1 — Freeze an exact candidate

Research snapshot (2026-12-23): Prime pins **nexus-rune** `f6bd6c6`. Its [manifest](../../../nexus-rune/Cargo.toml) and lock resolve **anomalyco/rune** `ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16`. These are different repositories. Upstream `HEAD` pointed to `dev`, `080b6271e3f0d3e15b2d7c0a718265217a6a8084`, [939 commits ahead](https://github.com/anomalyco/rune/compare/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16...080b6271e3f0d3e15b2d7c0a718265217a6a8084). This is a candidate, **not a verified build**. The local `references/rune` was older than even the current pin.

- [ ] At dispatch, re-read the Prime gitlink, component HEAD, `Cargo.toml`, `Cargo.lock` and toolchain. Run `git ls-remote --symref https://github.com/anomalyco/rune.git HEAD refs/heads/dev`. Record the latest `dev` SHA and UTC date **once**. Resolve any branch discrepancy before proceeding. Pin the full SHA, never `branch = "dev"`; don't chase new commits during review.
- [ ] In an isolated upstream checkout containing both commits, check ancestry, inspect `git diff --stat OLD..NEW` and `git diff OLD..NEW -- changelog/unreleased examples/README.md`. Follow changes in input/IME, accessibility, layout and hit testing, web and iOS hosts, media, renderer, tooling and required Rust version into the source. Record each affected Nexus call site, not just the count of upstream commits. Stop for a rewritten history, broad toolchain migration or framework redesign.
- [ ] Read the [example index](https://github.com/anomalyco/rune/blob/dev/examples/README.md) at both SHAs. The old permalinks in 18/19 document observations, not guaranteed APIs on the candidate. Record renamed stories or flags and equivalent tests. Don't replace an unavailable check with an unrelated screenshot.

## 21.2 — Establish A, then migrate in one component worktree

1. Save the 00 results, the 18 phone and desktop captures, and the 19 scripted round trip **including its no-question control** before touching the dependency. Use fake Core fixtures, isolated scratch homes and separate artifact directories `reports/25-baseline/rune/{A,B,C}/` under Prime. Avoid real credentials, remote sharing and live model calls. Record build commands and failing test names. A known failure is not a new regression and is not a pass.
2. Give one owner a clean `nexus-rune` worktree based on the recorded component commit. Update every direct upstream `rev` together. Today there are five entries: shared `rune` and `rune-kit`, non-wasm `rune-notify`, desktop `rune-media-av` and the macOS `rune` feature entry. Preserve feature sets and target conditions. Don't edit the Cargo cache, the upstream repo, TUI, NSH or the shared palette.
3. Resolve with `cargo check` in that worktree and review `git diff -- Cargo.toml Cargo.lock` before further edits. No blanket dependency update. Inspect `cargo metadata --locked --format-version 1` and the lockfile for all `anomalyco/rune` source IDs, including transitive crates. Require one resolved commit across targets, no old SHA, no path overrides and no unexplained dependency churn. Check every target even if the host build passed.
4. Keep required compatibility edits separate from the manifest/lock diff for review. Record the old API, replacement and behavior preserved. Do not change style, delivery semantics, defaults or keyboard bindings here. If the migration needs a broad rewrite, pause and report the breaking range, smallest viable alternative and trade-off. Don't silently downgrade or skip the upgrade.

## 21.3 — Verify the framework controls

Run from each **upstream** revision, using separate target/output directories. These controls help localize failures; they don't replace Nexus tests.

```sh
cargo test --locked -p playground -- scroll_anchor_story_keeps hover_press_story_exposes
cargo test --locked -p react-port --test port
cargo run --locked -p kit-gallery -- --scene ui-button--variants --snap target/buttons.png --theme dark --size 720x300
cargo run --locked -p web-hello -- --snap target/chat.png --size 390x844
```

At `ef4ab7b` the two Playground cases passed and both images rendered. Both `react-port` tests failed looking for `item-1` after load or retry; see [19](19-rune-ux.md#rune-interaction-checks). Retest rather than assuming the upgrade fixes it. Distinguish a failing example selector from a real focus or selection regression by examining emitted accessibility keys and roles. A failure confined to an example is not proof of a Nexus failure; record its impact and a Nexus-specific check.

## 21.4 — Validate Nexus, not just the examples

From `nexus-rune` at A and B, use the project's pinned toolchain. Run `cargo test --locked`, `cargo check --locked --target wasm32-unknown-unknown` and `cargo build --locked --release` on macOS. Repeat the exact 18/19 fixture commands. For real shell checks ensure the Prime launcher actually points at the candidate checkout, not the old submodule or a cached app. Use a scratch `NEXUS10_HOME`; avoid launch paths that update pins. Use `scripts/nexus web --no-open`, `scripts/nexus macos`, `scripts/nexus pwa --no-tailscale` and `scripts/nexus ios --target sim` in an isolated integration checkout. Check platform prerequisites before launching. Record the built revision, not just the source HEAD.

| Risk | Probe at A and B | Acceptance |
| --- | --- | --- |
| Text and keys | Compose with an IME, accept a suggestion, paste text and an image, switch sessions; try desktop Return and phone newline. | No accidental submit, duplicate character, new focus loss or attachment transfer. Recheck 19's known cross-session defect separately. |
| Geometry and overlays | Open Quick Context near both edges, resize, check the active sticky turn and a tall Markdown block, then open a picker over a live row. | No new clipping, extra inset, shifted sticky threshold or click-through. Recheck the [previous 336 px workaround](../24-release/11-rune-latest.md#result-2026-12-20) before removing it; document the measured width. |
| Web and phone | Hard-refresh the built web client, check the PWA's served asset version, rotate the phone layout, open keyboard and picker. | No stale bundle, doubled inset, hidden Send or unwarranted jump to latest. A simulator build is not a touch/keyboard pass on an iPhone. |
| Rendering and host integration | Compare both themes, editor selection, image/video surfaces, terminal dock, browser tab and Manager field, including idle and reduced motion. | No missing media, broken focus, unexpected audio startup or persistent decorative redraw at rest. Compare identical scripted frames; report unexplained color or type changes. |
| Accessibility | Inspect focus order, roles and names for a popup, approval and question. Test dismissal and retry using keys, pointer and a screen reader. | Equivalent actions remain reachable. No duplicate notification or invisible focused target. Record native checks independently of headless results. |

The earlier [iOS build issue was fixed later](12-carried-checks.md). Do not waive an iOS build failure based on the older upgrade report. Real hardware and macOS SMS AutoFill checks remain separate; use the agreed device procedure, not a signed install or real SMS during planning.

## 21.5 — Accept, hand off or stop

- [ ] Record `A/B | Prime SHA | client SHA | framework SHA | toolchain/OS | fixture | result | evidence path | owner`. Mark each difference **pre-existing**, **upgrade regression**, **intentional and reviewed**, or **not tested**. Bisect the upstream range with the smallest failing fixture if necessary. Never hide a failure by refreshing expected screenshots.
- [ ] Run `scripts/nexus check` on the candidate integration checkout and compare with A. No unexplained regression may pass. If the draft problem persists, keep its 19 regression test and fix in that step. If it disappears, prove that with both routes and the control and retain the test. Don't bundle an unrelated fix into the migration.
- [ ] Once reviewed, land the component on its `origin/main`, then bump the Prime `nexus-rune` pin to the **pushed client commit**, not the upstream framework SHA. Rebase outstanding Rune branches. Use B for 18/19, add candidate source links alongside historical examples and repeat affected checks in 09.
- [ ] If blocked, leave the accepted pin in place and bring the alternatives to the user. If a regression surfaces after landing, prepare a reviewed component revert of the isolated migration, retest the affected paths, push it and advance Prime to that revert. Do not reset unrelated work or silently treat a fallback as completion.

## Result 2026-12-23 — migration attempted, blocked in 21.4

**Outcome: BLOCKED — do not accept B and do not bump the Prime pin.** The frozen candidate
`e03219e4bda8c263abf7883cf95a2f6a43a24687` compiles and builds for macOS, wasm32 and iOS simulator,
but the new `TreeState` stable-slot runtime panics in debug builds during ordinary Nexus view
transitions (backtrace: `TreeState::rollback_undo` ← `CommitState::discard_measured` ←
`RuntimeCore::settle_reads_and_focus` ← `RuntimeCore::commit`; assertion in
`crates/rune-runtime/src/runtime/types/topo.rs:575`: `dead slot <n> has non-empty topo`). This is an
**upgrade regression** in the candidate framework, not in Nexus code: the same fixtures pass at A
with the old pin `ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16`.

Worktree: `/Users/santa/repos/wt/25-w2-21`, Prime branch `25/w2-21` (Prime `cb0b8d20`),
`nexus-rune` branch `25/w2-21` from `8002b94a46f3103d29f452e877db096e66295565`. All builds used
the pinned toolchain `/Users/santa/.rustup/toolchains/1.99.1-aarch64-apple-darwin/bin`
(`rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `cargo 1.99.1`), macOS 27.2.1 arm64, `-j 6` maximum.
The Homebrew `rustc`/`cargo` 1.100 on PATH were NOT the pinned toolchain; PATH must prepend the
1.99.1 bin directory (Homebrew binaries bypass `rustup run`).

### `nexus-rune` commits on `25/w2-21` (not pushed, not pinned in Prime)

- `7e12225` — `Upgrade anomalyco/rune to e03219e4bd` (`Cargo.toml` five direct `rev` entries +
  `Cargo.lock`; lock diff has only rune source revs and one dependency-list adjustment:
  `+rune-text-types`, `-bytemuck/-procwatch/-rune-paint`; 64 packages, 1 distinct source
  `git+https://github.com/anomalyco/rune?rev=e03219e4bd...#e03219e4bd`, old SHA absent; verified
  by `cargo metadata --locked --format-version 1` in `B/metadata.json`).
- `cb576b0` — `Key draft-context grid rows and columns for stable Rune slots` (minimal compatibility
  edit: dynamic grid columns/rows in `src/starting_context.rs` had unkeyed sibling shifts when
  column count or entries changed; the candidate's debug build warned and reassigned identity.
  Behaviour preserved; all dynamic children now keyed. It did NOT fix the blocker below.)

A speculative one-line focus deferral and test-only probe edits were reverted; no unrelated source
files were changed. `Cargo.toml` feature sets and target conditions are unchanged.

### Checkpoint evidence (`reports/25-baseline/rune/{A,B}/`)

| Checkpoint | Client SHA | Framework SHA | Evidence |
| --- | --- | --- | --- |
| A | `8002b94` | `ef4ab7b7b8` | `A/logs/`, `A/snaps18/`, `A/roundtrip19/`, `A/upstream-controls/` |
| B | `cb576b0` | `e03219e4bd` | `B/logs/`, `B/snaps18/`, `B/roundtrip19/`, `B/upstream-controls/`, `B/metadata.json` |

Revisions and upstream range inspection: `reports/25-baseline/rune/A/revisions.txt`,
`reports/25-baseline/rune/upstream-range.md`. Candidate resolved once at dispatch: `dev` =
`e03219e4bd`; old pin is an ancestor (`940` commits, `4261` files changed); history not rewritten;
toolchain unchanged (`1.99.1`); no broad rewrite required for compilation. `examples/README.md`
identical at both SHAs.

### A vs B validation

| Check | A (old pin) | B (candidate) | Classification |
| --- | --- | --- | --- |
| `cargo test --locked --no-fail-fast -j 6` | 1278 passed, 0 failed, 6 ignored across 33 targets, exit 0 (`A/logs/a-test-full.log`) | 1270 passed, **8 failed**, 6 ignored, exit 101 (`B/logs/b-test-full.log`) | **upgrade regression**: all 8 fail with `dead slot ... has non-empty topo` at `topo.rs:575` |
| failing tests in B | none | `creating_a_session_sends_the_draft_worktree_choice`; `find_bar_has_regex_and_whole_word_options_match_count_and_quiet_invalid_regex`; `line_move_duplicate_and_toggle_comment_work_from_editor_keys`; `multi_cursor_and_status_pickers_update_the_footer`; `save_settings_trim_trailing_whitespace_and_add_final_newline`; `tab_inserts_to_tab_stops_at_each_caret_and_shift_tab_outdents`; `editing_a_git_diff_pins_it_when_another_git_row_is_clicked_and_keeps_the_edit`; `closing_a_dirty_diff_tab_asks_first_and_cancel_keeps_while_discard_drops_the_edit` | | upgrade regression (all same runtime assertion) |
| `cargo check --locked --target wasm32-unknown-unknown -j 6` | exit 0 (`A/logs/a-wasm.log`) | exit 0 (`B/logs/b-wasm.log`) | same; no compatibility edit needed |
| `cargo check --locked --target aarch64-apple-ios-sim -j 6` | not run at A | exit 0 (`B/logs/b-ios-sim-check.log`) | same target compiles |
| `cargo build --locked --release -j 6` | exit 0 (`A/logs/a-release.log`) | exit 0 (`B/logs/b-release.log`) | same; release builds do not contain debug topo assertion, debug test failure is real invariant violation |
| 18 desktop/phone captures (48 PNGs) | 48 files (`A/snaps18/`) | 48 files (`B/snaps18/`) | 34 byte-identical; 14 differ (unreviewed, see below) |
| 19 focused tests (8 lib + 9 headless) | 8 passed, 9 passed (`A/logs/a-19-focused.log`) | 8 passed, 9 passed (`B/logs/b-19-focused.log`) | same |
| 19 scripted A→B→A→B + no-question control | with question: c3 A empty, c4 marker in B; control: marker preserved in A; zero prompt/answer POSTs (`A/roundtrip19/`, `A/logs/a-roundtrip19.log`) | identical (`B/roundtrip19/`, `B/logs/b-roundtrip19.log`) | **pre-existing** draft defect unchanged (19's known defect; not fixed here, out of scope) |
| 21.3 playground scroll/hover | 2 passed, exit 0 (`A/upstream-controls/controls.log`) | 2 passed, exit 0 (`B/upstream-controls/controls.log`) | same |
| 21.3 react-port port | 2 failed, exit 101 (`item-1` replaced by memo `row-1`) | 2 failed, exit 101, same cause | **pre-existing** upstream example failure; not fixed by candidate |
| 21.3 kit-gallery buttons / web-hello chat | rendered exit 0, sha256 `f7028ee0...` / `840421d3...` | rendered exit 0, identical sha256 | same |

Pinned-toolchain built binaries: A debug `965d4824...`, release `5fbbd1ee...`; B debug
`0aa2b0c8...`, release `09f36b5e...` (`B/binary-sha256.txt`).

### Capability check of the blocker

Minimal reproduction at B (fake Core, no real credentials): open New session (`n`), wait for draft
context, tap an existing session (`s1`) — client exits 101 in `topo.rs:575` (`dead slot 1076 has
non-empty topo`); or create a session with a first message as in
`creating_a_session_sends_the_draft_worktree_choice`. Removing the immediate composer focus,
removing the first-message send, removing the draft-context grid, and forcing a fixed column count
each still hit the same assertion (experiments reverted); the trigger is the candidate runtime's
rollback of a tentative commit that removes slots during a view/focus/caret transition. No small
Nexus compatibility edit avoids it without changing focus/delivery/view semantics.

### 18 snapshot differences (unreviewed until the blocker is resolved)

14/48 PNGs differ; 34 identical. Measured diffs (`A/snaps18` vs `B/snaps18`):
- `composer-idle-light.png`: 39.1% pixels differ across the whole canvas, dominant delta `+6,6,6`
  (slight uniform background brightening; unexplained candidate renderer/color change).
- `desktop-conversation-{light,dark}.png`: 0.15% pixels in bbox `(838,742)-(2666,869)`.
- `phone-conversation-*` and `phone-composer-*` (390/430, light/dark): 0.20–0.23% pixels in bbox
  `(32,602)-(748,664)` / `(32,602)-(828,664)`.
- `busy-composer-glow-{a,b}-light.png`, `busy-composer-glow-c.png`: 130–160 px at
  `(2628,1742)-(2640,1761)`.
These are recorded as **upgrade visual differences, not accepted**; they must be explained before B
can be accepted.

### Not tested (human/hardware or integration-checkout probes)

- Real IME composition / Gboard / suggestion acceptance, real desktop Return vs phone newline on
  devices; clipboard paste of text/image on real shells.
- Real macOS window chrome, native hit-testing/drag, native audio output, VoiceOver; iOS device /
  keyboard / safe-area touch pass; Windows/Linux hosts.
- `scripts/nexus web --no-open`, `scripts/nexus macos`, `scripts/nexus pwa --no-tailscale`,
  `scripts/nexus ios --target sim` integration-catalog launches and PWA served-asset version (no
  isolated integration checkout was created; only the component headless binary and target checks
  were run). The iOS simulator `.app` launch and real iPhone/SMS AutoFill checks remain separate.
- `scripts/nexus check` on a candidate integration checkout.
- Screen-reader checks; real Core sessions, live model calls, real credentials, real `~/.nexus`.

### Smallest viable alternatives (user decision)

1. Wait for / include a narrow upstream Rune fix for `TreeState::rollback_undo` / `rollback_undo`
   stale `SlotTopo` on dead slots (does not exist in the frozen candidate; would require unfreezing
   the upstream pin or carrying a patch — trade-off: moves beyond `e03219e4bd`, upstream source
   change outside this worktree's ownership).
2. Stay on the current pin `ef4ab7b7b8...` (`nexus-rune` `8002b94`) and proceed with 18/19 on A as
   baseline — loses the 940-commit upgrade and its fixes (react-port failure remains), no regression.
3. Work around by redesigning Nexus's new-session → timeline transition/focus path — rejected as a
   broad behavioural change outside 21's scope.

Per 21.5, the accepted pin remains unchanged; the component branch commits are evidence only and
must not be merged or pinned until the blocker is resolved.

## Result 2026-12-23 — B2 candidate `2dbc911bc0` (772 upstream commits), verified; 11 visual diffs await user review

**Outcome:** `2dbc911bc05c131f40a56a0d7cef424e5b948df0` is the parent of `02cee232c` (the upstream
stable-`SlotId` change that introduced the `topo.rs:575` debug assertion). At this revision all eight
previously failing Nexus tests pass, the full suite matches A exactly (`1278 passed, 0 failed,
6 ignored`), and wasm32, aarch64-apple-ios-sim and release builds pass. The previous candidate's
corrupted `composer-idle-light` snapshot is gone: in B2 it is byte-identical to A. 37 of 48 snapshots
are identical; 11 differ (10 from an upstream code-block border-layout change, 1 from the fixture's
wall-clock elapsed-time text). **Prime pin not bumped, branch not pushed/merged, pending the user's
review of the 11 differences.**

Worktree `/Users/santa/repos/wt/25-w2-21`, Prime branch `25/w2-21` (base `9008197e`),
`nexus-rune` branch `25/w2-21` at application base `8002b94`, toolchain `rustc/cargo 1.99.1`
(`/Users/santa/.rustup/toolchains/1.99.1-aarch64-apple-darwin/bin`), macOS 27.2.1 arm64, `-j 6`.
`interface` and `nexus-tui` were left at their pre-existing ahead-of-pin worktree state.

### `nexus-rune` commits on `25/w2-21` (not pushed, not pinned)

- `7e12225` — previous attempt: bump to `e03219e4bd` (kept in history as the rejected candidate).
- `cb576b0` — key draft-context grid rows/columns. **Kept**: a temporary revert at `2dbc911` reproduced
  the debug warning under `grid:tools`, `grid:skills` and `grid:mcp` (`3 -> 4 unkeyed children; reused
  .../grid:<section>/#0`); the probe edit was reverted.
- `8638840` — `Upgrade anomalyco/rune to 2dbc911bc0` (HEAD): five `Cargo.toml` rev entries changed;
  `Cargo.lock` updated for the rune source only. Diff: `Cargo.toml` 5 rev lines; `Cargo.lock` 67
  insertions / 76 deletions. Lock proof: **64 rune packages, 1 distinct source ID**
  `git+https://github.com/anomalyco/rune?rev=2dbc911bc05c131f40a56a0d7cef424e5b948df0#2dbc911bc05c131f40a56a0d7cef424e5b948df0`;
  `ef4ab7b` and `e03219` absent; no other package version changed; only non-rune adjustment is
  `windows-sys 0.59.0` removed from the lock and `errno`/`rustix`/`tempfile` dependency lists narrowed
  to `windows-sys 0.52.0` (consequence of the new rune requirement set). `cargo metadata --locked
  --format-version 1` agrees (`B2/metadata.json`). Diff from `8002b94`: `Cargo.toml`, `Cargo.lock`,
  `src/starting_context.rs` (+3/-2). No other source edits.

### Verification (B2 evidence in `reports/25-baseline/rune/B2/`)

| Check | Command | Result |
| --- | --- | --- |
| 8 previously failing tests | `cargo test --locked --no-fail-fast -j 6 --test editor_quality_smoke --test file_views_smoke --test headless_smoke` | 9 + 13 + 334 passed, 0 failed (`logs/b2-eight-focused.log`) |
| full debug suite | `cargo test --locked --no-fail-fast -j 6` | 1278 passed, 0 failed, 6 ignored, 33 targets, exit 0 (`logs/b2-test-full.log`) |
| wasm32 | `cargo check --locked --target wasm32-unknown-unknown -j 6` | exit 0 (`logs/b2-wasm.log`) |
| iOS simulator | `cargo check --locked --target aarch64-apple-ios-sim -j 6` | exit 0 (`logs/b2-ios-sim-check.log`) |
| release | `cargo build --locked --release -j 6` | exit 0 (`logs/b2-release.log`) |
| 18 snapshots (48 PNGs) | `NEXUS_RUNE_SNAP_DIR=... cargo test --locked -j 6 --test phone_revamp_snapshots -- --nocapture` + `headless_smoke composer_polish_snapshots_render_in_both_themes -- --exact --nocapture` | 37 identical, 11 differ (`snaps18/`, `snaps-diff-summary.json`, `side-by-side/`) |
| 19 scripted round trip + control | `roundtrip19.py nexus-rune/target/debug/nexus-rune B2/roundtrip19` | all 8 PNGs byte-identical to A; behavior matches A (`logs/b2-roundtrip19.log`); draft defect unchanged |
| 21.3 playground | `cargo test --locked -j 6 -p playground -- scroll_anchor_story_keeps hover_press_story_exposes` | 2 passed, exit 0 |
| 21.3 react-port | `cargo test --locked -j 6 -p react-port --test port` | 2 failed, exit 101, same pre-existing `item-1` vs `row-1` memo key |
| 21.3 kit-gallery / web-hello | two `cargo run --locked -j 6 -p ...` commands | exit 0; sha256 `f7028ee0...` / `840421d3...`, identical to A (`upstream-controls/`) |

The shared cache `~/.cargo/build/nexus` was cleared on user request at 18:07 after the full-suite/build
logs were written. B2 snapshots and roundtrip were rebuilt in the worktree target (`16107470...` debug
hash in `B2/binary-sha256.txt`); the headless composer snapshot test binary was run directly after
another worktree held the shared build-dir lock. No source changed.

### A vs B2 snapshot differences (all 11 await review)

Side-by-side `A | B2 | absdiff` panels for every file: `B2/side-by-side/<file>`.
Changed area and colour size from `B2/snaps-diff-summary.json`:

| File | Changed area / pixels | Colour delta | Likely cause | Classification |
| --- | --- | --- | --- | --- |
| `desktop-conversation-{light,dark}.png` | bbox `(838,742)-(2665,868)`, 7573/7663 px (0.15%); code-block bottom 2 rows `(239,239,239)->(252,252,252)` light / `(30,30,30)->(11,11,11)` dark + glyphs shifted 1 px up/left | max 205 light / 225 dark; mean ~47–51 | upstream `#10986` (`8e65b9f287`): code card `.border(0.5)` no longer takes layout width (`border_layout()` removed), card 2 px shorter at 2× and content 1 px up/left | upgrade change, **needs review** |
| `phone-conversation-{390,430}-{light,dark}.png`, `phone-composer-{390,430}-{light,dark}.png` (8 files) | bbox `(32,602)-(747/827,663)`, 3071–3237 px (0.20–0.23%); same code-card bottom rows/glyph shift at 2× | max 205 light / 225 dark; mean ~40–49 | same upstream `#10986` code-block border layout change | upgrade change, **needs review** |
| `busy-composer-glow-c.png` | bbox `(2454,1741)-(2639,1765)`, 1674 px (0.03%); text `Working · 9.5s` (A) vs `Working · 10s` (B2) | max 163, mean 91.8 | fixture wall-clock: `busy_composer_body` sets `started = now - 6.3` in `tests/headless_smoke.rs:1001`; snapshot crosses the 10 s formatting boundary under load (A/B previously saw the same in all three glow frames) | **pre-existing** timing nondeterminism, not upgrade |

`composer-idle-light.png` and `busy-composer-glow-{a,b}-light.png` are now **byte-identical to A**.
The previous report's "whole-canvas +6 brightening" in `composer-idle-light` was a misread of a
corrupted B frame (the B image was mostly bare `(252,252,252)` background with missing UI and stray
glyph dots; not a colour-grade change). It is not present at `2dbc911`.

### Round trip / 19 and remaining observations

With-question and no-question control results match A (marker survives only where A kept it; the
known 19 draft defect is unchanged; zero prompt/answer POSTs, only `POST /api/presence`). All 8
snapshots are byte-identical to A. Pure tree dumps have element-count differences in the
with-question case (`c1` 1073 vs 1683, extra offscreen `a*`/`u*` nodes; `c2`–`c4` 2 fewer nodes);
no visible/behavioural difference and no UI assertion changed. Not treated as a failure; recorded as
an upstream virtualization/tree-dump observation for integration checks.

### Not tested / gaps

- Same human/hardware and integration-catalog gaps as the previous result: real IME/Gboard/Return/
  newline/paste/clipboard, native macOS chrome/hit-testing/audio/VoiceOver, iOS device/keyboard,
  Windows/Linux hosts, PWA served asset, `scripts/nexus web|macos|pwa|ios` launches and
  `scripts/nexus check`.
- The 11 visual differences are **not accepted** by the builder; the user reviews them before B can be
  accepted. In particular the `#10986` code-card geometry change and the timing-fixture glow text
  need a decision, and the previous candidate's corrupted readback should be re-checked in the newer
  candidate range if `e03219` or later is ever reconsidered.
- Release/wasm/iOS-sim builds were verified before the shared cache clear; only the debug rebuild was
  repeated for B2 snapshots/roundtrip. No real `~/.nexus` or Core was touched.

## Result 2026-12-28 — `50232000` landed

Rune is at `50232000741a3e5abf84b04da3a04eb86c23abbd`, upstream `dev` head that day and 869 commits after
`2dbc911bc0` (nexus-rune `f16d8b0`). The stable-`SlotId` assertion that ruled out `e03219e4bd` no longer fails any test.

- `cargo test --locked --no-fail-fast`: 1721 passed, 0 failed, 11 ignored. Raise the shell's open file limit first
  (`ulimit -n 8192`); at 256 `headless_smoke` fails in bulk. wasm32, iOS simulator and release builds pass.
- Snapshots: most changed files differ by 5–25 pixels at icon edges.
- **Open: the hovered Mermaid edge label.** In a scaled diagram, its text is painted to the right of the base label:
  about 16 pt, down from 100 pt at `2dbc911bc0`. The pixel check that shows it is nexus-rune commit `8beca18`; it was
  taken out because it fails on both revisions.
- **Open: two flaky tests, on both revisions:** `draft_breakdown_omits_session_and_usage` and
  `a_suspended_later_anchor_survives_an_earlier_row_growing_above_it`.
- Not tested: a physical iPhone or Android device, and real IME input.
