# 00 — Baseline before IDE work

**Status:** Done 2026-12-23. **After:** 24 release (24/07). **Then:** everything else.

- Run `scripts/nexus check` on `main`; record the commit, duration and exit code here. Fix only regressions caused by
  merged work; report anything larger.
- Capture paired Rune/TUI "before" screenshots (screenshot skills, not ad-hoc scripts): Files sidebar expanded, a
  source tab, an image tab, a video tab, a Git status list with a diff tab, the command palette. Save under
  `reports/25-baseline/` and list them here.
- Check every submodule is at its `origin/main`.
- Record the Prime gitlink for `nexus-rune` and the separate upstream Rune Cargo revision. Preserve this checkout for [21's pre-upgrade comparison](21-rune-framework.md) before changing dependencies.

**Done when:** green gate recorded, screenshots listed, pins confirmed.

## Result (2026-12-23)

Run in a fresh worktree of Prime `0b981b8c`, Apple silicon, 12 cores, with other builds running on the machine.

- **Gate: every step passes, but not in one unbroken `scripts/nexus check` run.** The first run stopped at the Core
  tests after 102 s, exit 1: 3,365 passed, 8 failed, 3 collection errors. A fresh worktree's venv has no `voice`
  extra (`numpy`), which accounts for four failures and the three errors; the other four were timing-sensitive tests
  that passed on rerun. After `uv sync --extra voice`: 3,415 passed, 20 skipped, 1 failed in 65 s
  (`test_code_cell_can_start_and_read_a_background_job`; passed 3 of 3 alone). The remaining 23 steps were then run
  one by one and all exited 0.
- **Timing-sensitive Core tests seen failing under load:** the one above, two PTY verification cases, the PTY relative
  profile lookup and a browser screenshot case. Not regressions; not fixed here.
- **Pins:** all submodules clean and at `origin/main`, except `nexus-voice`: Prime and both clients pin `1faf106`,
  `origin/main` is `200d0e5` (iOS audio session support). `nexus-tui` pins interface `80166926`, Prime `ed706897`.
- **Rune:** Prime pins `nexus-rune` `f6bd6c63`; its Cargo pins upstream Rune `ef4ab7b7`. Both stay available by commit
  for [21](21-rune-framework.md).
- **Screenshots:** [reports/25-baseline](../../../reports/25-baseline/README.md) (14 images, with seeding and capture
  scripts): `files-expanded`, `source-tab`, `image-tab`, `video-tab`, `git-diff` and `command-palette` for each client,
  plus `live-markdown-rune` and `header-tui`.
