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

Research snapshot (2026-12-23): Prime pins **nexus-rune** `f6bd6c6`. Its [manifest](../../nexus-rune/Cargo.toml) and lock resolve **anomalyco/rune** `ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16`. These are different repositories. Upstream `HEAD` pointed to `dev`, `080b6271e3f0d3e15b2d7c0a718265217a6a8084`, [939 commits ahead](https://github.com/anomalyco/rune/compare/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16...080b6271e3f0d3e15b2d7c0a718265217a6a8084). This is a candidate, **not a verified build**. The local `references/rune` was older than even the current pin.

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
