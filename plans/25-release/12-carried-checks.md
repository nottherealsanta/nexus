# 12 — Checks carried over from 0.24

**Status:** 1 closed by decision, 2 not started. **After:** — (any time; needs the user's hardware). Moved from 0.24 on
2026-12-22.

0.24.0 shipped (`v0.24.0`, 2026-12-21) with these checks still open:

1. **iOS real-device run** ([24-release/05-phone-revamp.md](../24-release/05-phone-revamp.md)): **dropped; the phone
   client stays the PWA** (user, 2027-01-02). Push is required, and a free Apple account cannot give an app the push
   entitlement. Relaying through Bark or ntfy works on paper but opens that app first, which the user rejected. Only a
   paid Apple Developer account would change this.
   Tried that day: a release device build of Rune, a free 7-day profile issued by command-line `xcodebuild`, signing
   and a Wi-Fi install all worked. Signing must run in the desktop (Aqua) login session; from Core's background
   session `codesign` fails with `errSecInternalComponent`. The app was never launched (the certificate was not
   trusted on the phone), so the native phone UI is still unchecked. It was uninstalled afterwards.
2. **macOS AutoFill banner** ([24-release/11-rune-latest.md](../24-release/11-rune-latest.md), step 5): check that the
   "Fill code … From Messages" banner no longer appears in the desktop app after the rune update. Needs a real SMS
   code on the user's Mac.

## Done when

Both checks have a recorded result (pass, or a new plan item for the failure) here and in the 24 files they came from.
