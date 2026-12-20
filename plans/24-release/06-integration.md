# 06 — Integration and design review

**After:** 01–05, 10 and 11 merged. One owner; nothing runs in parallel with it.

## Do

1. All component pins at `origin/main` (except the deliberate `nexus-voice` pin, see README), `nexus components
   status` clean, no worktrees left (`git worktree list` in Prime and each component).
2. Both client suites (`cargo test` in nexus-tui and nexus-rune), `interface/check_manifest.py`, then one full
   `scripts/nexus check` on an idle machine.
3. Paired screenshots of the changed surfaces (rail, resource popovers incl. subagents and kernel details, phone
   screens) in dark and light; review them together for consistency and fix small slips (or send back to the step's
   owner). Present them to the user before step 07.
4. Restart Core / rebuild the clients the user runs so they test the merged build.
5. `CHANGELOG.md` Unreleased: entries for 01–05, 10 and 11.

## Done when

Green check output recorded here; screenshots reviewed by the user; changelog updated.
