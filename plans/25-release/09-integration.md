# 09 — Integration

**Status:** Early pass done 2026-12-24; the final pass waits for 16.3–16.5. **After:** 01–08, 14–21.

**Early gate (2026-12-24):** `scripts/nexus check` on Prime `80203a9c` (Rune `d8c8d78`, TUI `8ac5c88`), uninterrupted, 29 min 8 s,
exit 0, with a private `CARGO_BUILD_BUILD_DIR`. Not a clean record of one commit: 16.3 was merged into this checkout at 10:12,
two minutes into the run, so the Core tests may have seen mixed code. Run the final gate in its own worktree. The run before it stopped in Core: a macOS `EPERM` when stopping an exited worker group (fixed
in `80203a9c`), one test race (fixed), and three load-sensitive tests (fuzzy file search at 99 ms against 50 ms; two recorder
API tests with a slow disk) that passed alone and in this run. Every submodule was at its `origin/main`. Repeat after 16.

**Live desktop checks (2026-12-24, scratch Core, headless Chrome, 600–1440 wide):** fixed Go to a session in a project whose
layout was still loading (the palette, notifications and links share the path), Go from a new-session draft, footer items drawn over
each other or cut to fragments, keyboard reach and focus rings in the header, tabs, composer and footer, and "Copied" never
showing on web (older than 0.25). Not checked: the macOS window (drag by the header), a live run with subagents and a
timer together (tests cover its layout), and the palette and notification paths live. With a draft while a turn runs, Tab queues
and never leaves the message box; unchanged.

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
