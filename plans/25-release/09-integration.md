# 09 — Integration

**Status:** 2026-12-25: the release candidate passed the gate; waiting only for the user's try of the phone preview.
**After:** 01–08, 14–25.

**Release gate (2026-12-25, 22:28), candidate `fe3b4df6`** (branch `25/candidate`: `main` `906218b6` plus Rune `25/phone` `4940307`, nexus-nsh
`88c419d`, changelog and ledger): one uninterrupted `nexus check` on a quiet machine, own worktree and private build folder, exit 0 in 32
minutes. Core 4,041 passed, 20 skipped; Rust 3,349 passed, 21 ignored; NSH host 17. `nexus check-apps` on the same Rune commit: 49 of 49 (web
1440 and 600 in Chrome, phone in WebKit, terminal).

**Not verified, for the release notes:** a real iPhone run of the native app, the macOS window (drag by the header) and AutoFill checks, two
real accounts of one provider, a real Manager voice call on the web, Core's pauses measured on the real Core.

**Combined check (2026-12-25), `fda8716e`** (Rune `c39c3a3`, TUI `7b11bb2`): every step of `nexus check` passed, in two parts:
Core (3,866 passed), TUI and the terminal emulator in one run that stopped at one Rune test under a load of 55
(`wake_elsewhere_keeps_the_blinking_dark_blue_dot_grid`, then 3 of 3 alone), and the rest separately. Not the release gate.
After it the Core branches of step 25 were merged; the suite is red there and not triaged (handoff).

**Live check of the built apps (2026-12-25, scratch Core, Chrome at 1440/600/390, and the TUI).** Passed: Steer and Interrupt
(each message ran once), Continue, ten first messages in a row and two identical ones, location line and its actions in a
worktree, Manager dots position and twinkle, empty session list, Settings and Usage pages. Found:
- No Mermaid or highlighting on the web: `scripts/nexus` built with an older Rune revision than the client. Fixed: the
  revision comes from `nexus-rune/Cargo.toml`.
- Starting a Manager call crashed the web app (`Instant::now` on wasm, since 12-19). Fixed; `nexus check` now lints for it.
- Waiting messages unreadable at 600 px and on the phone. Fixed: the message has its own line.
- Repeated live the same day on the built web app at 1440 and 390 px: Manager call start, red dots, Send, Steer, Interrupt,
  Continue and reload pass. Diagrams still drew unreliably on a cold load (never on the phone layout) because nothing redrew
  when their layout was ready; fixed in Rune `52dc33d`, then 4 of 4 cold loads at each width. Not checked: Interrupt with a new
  message at 390, and whether code highlighting can miss the same redraw.

**Landed 2026-12-25:** `23762b8d` on `main`. Core 4,040 passed, 20 skipped; ruff clean. Not the release gate.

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
