# 10 — Release 0.25.0

**Status:** Ready, waiting for the user's OK on the phone preview. Then: push Rune `4940307` and nexus-nsh `88c419d` to their `main`,
merge `25/candidate`, and follow the procedure below. If the phone changes, rerun the affected suites and `nexus check-apps`. **After:** 09. **Decided (user, 2026-12-25):** publish once `nexus check` passes, listing the iPhone
run, macOS window and AutoFill checks, second real account and final screenshot review as not verified. The language-server
question is settled: off by default ([16](16-lsp-kernel.md)). Before tagging, also run `nexus check-apps` on the release commit.
The changelog lacks the phone work of [24](24-phone-feel-speed-look.md) until it lands.

Follow the same procedure as [24-release/07-release.md](../24-release/07-release.md): version bump, changelog
(cover the IDE features and Rune UI/UX changes), tag, build, publish. Update the homepage and README feature
lists with the new screenshots from 09. Keep the current homepage video unchanged.
