# Phone PWA captures (2026-12-04)

The experimental iPhone PWA (plans/63-pwa-experiment.md), built with `NEXUS_PWA=1` and served by
`node scripts/serve.mjs --pwa --port 4830 --static dist-pwa/Nexus`, rendered in Chrome at an iPhone-sized screen
(3× device pixels, 1170×2532):

- `sessions.png`: the phone Sessions tab. The tab bar is flush with the bottom and the home-indicator inset is the
  white area below it.
- `settings.png`: the Settings tab with the PWA-only Notifications group. Enabling is offered because the capture
  simulates a home-screen web app.

The capture simulates the iOS standalone layout that produced the original bug: `navigator.standalone = true`,
`screen` 390×844, a layout viewport only 797 tall (short by the 47 pt top safe area), and safe-area insets
top 47 / bottom 34. The screenshot is captured beyond that short viewport to show the corrected 844 pt surface.
The browser chrome at the top belongs to the capture tool, not to Nexus. The normal `nexus web` build on 4820 is
unaffected.
