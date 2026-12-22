# 12 — Checks carried over from 0.24

**Status:** Not started. **After:** — (any time; both need the user's hardware). Moved from 0.24 on 2026-12-22.

0.24.0 shipped (`v0.24.0`, 2026-12-21) with these checks still open:

1. **iOS real-device run** ([24-release/05-phone-revamp.md](../24-release/05-phone-revamp.md)): the iOS build was
   fixed (nexus-rune `2ca06ce`) and the simulator bundle builds, but nothing was signed or installed on a phone (no
   provisioning profile). Use the `nexus-ios-device` skill: build, install, launch, connect to Core, screenshot the
   revamped phone UI and the Manager dot field.
2. **macOS AutoFill banner** ([24-release/11-rune-latest.md](../24-release/11-rune-latest.md), step 5): check that the
   "Fill code … From Messages" banner no longer appears in the desktop app after the rune update. Needs a real SMS
   code on the user's Mac.

## Done when

Both checks have a recorded result (pass, or a new plan item for the failure) here and in the 24 files they came from.
