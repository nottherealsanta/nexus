# Phone PWA captures (2026-12-04)

The experimental iPhone PWA (plans/63-pwa-experiment.md), built with `NEXUS_PWA=1` and served by
`node scripts/serve.mjs --pwa --port 4830 --static dist-pwa/Nexus`, rendered in Chrome at a 390×844 iPhone viewport
(3× device pixels, 1170×2532):

- `sessions.png`: the phone Sessions tab (the app defaults to the phone shell despite the browser's desktop width).
- `settings.png`: the Settings tab with the PWA-only Notifications group. The browser is not in standalone mode, so
  the control reads "Not installed · Add to Home Screen first" instead of offering Enable.

The browser chrome at the top of the settings capture belongs to the capture tool, not to Nexus. The normal
`nexus web` build on 4820 is unaffected.
