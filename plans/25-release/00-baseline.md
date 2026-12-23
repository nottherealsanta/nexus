# 00 — Baseline before IDE work

**Status:** Not started. **After:** 24 release (24/07). **Then:** everything else.

- Run `scripts/nexus check` on `main`; record the commit, duration and exit code here. Fix only regressions caused by
  merged work; report anything larger.
- Capture paired Rune/TUI "before" screenshots (screenshot skills, not ad-hoc scripts): Files sidebar expanded, a
  source tab, an image tab, a video tab, a Git status list with a diff tab, the command palette. Save under
  `reports/25-baseline/` and list them here.
- Check every submodule is at its `origin/main`.
- Record the Prime gitlink for `nexus-rune` and the separate upstream Rune Cargo revision. Preserve this checkout for [21's pre-upgrade comparison](21-rune-framework.md) before changing dependencies.

**Done when:** green gate recorded, screenshots listed, pins confirmed.
