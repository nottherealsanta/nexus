# 06 — Integration and design review

**After:** 01–05 and 11–20 merged. One owner; nothing runs in parallel with it.

## Do

1. All component pins at `origin/main` (except the deliberate `nexus-voice` pin, see README), `nexus components
   status` clean, no worktrees left (`git worktree list` in Prime and each component).
2. Both client suites (`cargo test` in nexus-tui and nexus-rune), `interface/check_manifest.py`, then one full
   `scripts/nexus check` on an idle machine.
3. Paired screenshots of the changed surfaces (rail, resource popovers incl. subagents and kernel details, phone
   screens) in dark and light; review them together for consistency and fix small slips (or send back to the step's
   owner). Present them to the user before step 07.
4. Restart Core / rebuild the clients the user runs so they test the merged build.
5. `CHANGELOG.md` Unreleased: entries for 01–05 and 11–20.

## Done when

Green check output recorded here; screenshots reviewed by the user; changelog updated.

## Result (2026-12-21)

- Clean pins/worktrees: `scripts/nexus components status` clean and one worktree per repo; `nexus-voice` is the
  deliberate pin mismatch from the README (`1faf106` pin; restored to that checkout after it was found moved to
  `200d0e5` during the final run).
- Suites before the gate: `cargo test` in `nexus-tui` and `nexus-rune` passed; `python3 interface/check_manifest.py`
  ok (266 commands, 45 slash names, 13 settings sections, 68 rows).
- **Green gate on Prime `9e071a42`:** `scripts/nexus check`, 2026-12-21 13:20:27–13:33:54 (807 s), exit 0.
- Fixes landed to reach green:
  - `nexus-tui` `21cd9b9`: clippy `single_match` at `src/app.rs:21471` and rustfmt drift in 9 files (Prime pin
    `4736a5f2`).
  - `nexus-rune` `d0defe9`: the wake-elsewhere smoke test now snapshots at 4.4 s instead of 2.2 s after it failed
    under parallel load in two full runs while passing standalone (Prime pin `9e071a42`).
- Flakes and environment: one check run failed only at `check_md_links.py` because local git config lacked
  `submodule.*` entries for `nexus-tui`, `nexus-rune` and `interface` (`git submodule init` fixed it; no repo
  change).
- `CHANGELOG.md` Unreleased has user-facing entries for steps 01–05 and 11–20.
- Follow-up fixes after the green gate (2026-12-21):
  - `nexus-tui` `e697cae`: remove the root agent's row from the left-sidebar Subagents section (`render.rs`,
    `app.rs`, `ui.rs`), drop its keyboard cursor slot and update the behaviour tests.
  - `nexus-rune` `3029bf6`: phone light mode — user message band uses `panel` with a `secondary` rule, and the
    approval "Open" button gets a `border` like desktop secondary buttons.
- Screenshot review waived by the user: the surfaces were already checked in wave B; verification shots are in
  `/private/tmp/p24-shots/final/` (`tui-subagents.png`, `phone-conversation-390-light.png`,
  `phone-sessions-390-light.png`).
- Subagent popover follow-up (2026-12-21, user decision): no parent/back row in the Subagents popover; chip and
  header show `working/total` (`1/17`) in both clients (nexus-rune `98088f9`, nexus-tui `a9a6c97`, Prime
  `1b61a2e5`), tested and screenshotted in `/private/tmp/p24-shots/final/popover-*.png`.
- Clients rebuilt with `scripts/nexus build --no-update` (TUI release + Rune web; plain `nexus build` moves
  `nexus-voice` off its pin). Core restart left to the user (`scripts/nexus restart`; it interrupts running turns).
- Known gaps: the full nexus-rune `cargo test` exceeded the 600 s tool limit (phone, popover and smoke suites rerun
  green); nexus-rune `cargo clippy -D warnings` / `cargo fmt --check` fail on untouched files at baseline and are
  not part of `nexus check`.
- Step 21 (added 2026-12-21) is not merged yet: when it lands, 06 re-runs the gate for it before 07.
