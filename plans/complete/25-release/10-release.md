# 10 — Release 0.25.0

**Status:** Tagged `v0.25.0` (2026-12-25) at `759bcf12`, PR #116, on the user's go after the phone preview. **After:** 09.

- Rune `4940307` and nexus-nsh `88c419d` pushed to their `main`; `25/candidate` merged as `cdbc727f`. `nexus check-apps` on that
  commit: 49 of 49. The release commit adds only the version and changelog.
- Notes were moved from Unreleased to 0.25.0 by hand, as for 0.24.0, and the GitHub release text was replaced with them.
- Not verified, by the user's decision: the iPhone run, macOS window and AutoFill checks, a second real account and the final
  screenshot review; also a real Manager voice call on the web and Core's pauses in daily use.
- **GitHub CI on `main` is red, also for this release.** In the run on `906218b6`: 14 of the 15 failing language-server tests need
  ripgrep, which the runner lacks (hiding it locally fails the same ones); `test_watched_changes_wait_for_the_first_readiness`
  allows a server 0.1 s to start; Manager and voice tests need `numpy`; the TUI's `an_hh_mm_time_is_the_next_occurrence` fails in UTC.

Left after the release:

- [ ] Make CI green: install ripgrep, sync the voice extra, fix the two tests above and look at the time-limit failures
- [ ] Homepage and README feature lists with new screenshots

## Procedure

Follow the same procedure as [24-release/07-release.md](../24-release/07-release.md): version bump, changelog
(cover the IDE features and Rune UI/UX changes), tag, build, publish. Update the homepage and README feature
lists with the new screenshots from 09. Keep the current homepage video unchanged.
