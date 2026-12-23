# 09 — Integration

**Status:** Not started. **After:** 01–08, 14–21.

- Merge each step's branches (one at a time; rebase manifest conflicts), push components to `origin/main`, bump all
  pins in one Prime commit per client pair.
- Run both client suites, `nexus-core` tests and `scripts/nexus check`; record commit, duration, exit code.
- Paired "after" screenshots matching 00's set plus each step's new surfaces; review with the user.
- Confirm the pinned client resolves [21's accepted framework SHA](21-rune-framework.md). Review A → B migration differences separately from B → C design changes; replay the draft isolation regression and no-question control.
- Verify [18](18-rune-visual-polish.md) and [19](19-rune-ux.md) together on web, macOS and iPhone. Compare
  matched screens and replay interruption, approval, draft and recovery journeys. Record evidence by platform;
  do not count untested native interactions as passes.
- Docs: `docs/files.md`, `docs/git.md` (if created), keyboard docs, `docs/README.md` index, porting-ledger rows for
  any approved client difference; tick every step in the README table.
