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
