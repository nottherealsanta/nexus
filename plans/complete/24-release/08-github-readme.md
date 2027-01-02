# 08 — A GitHub README that sells it (pictures, GIFs, video)

**After:** 06 for screenshots and GIFs (features final); the video embed after 09. Can be drafted alongside 07.

User request (2026-12-20): "we need a good readme with picture, gif and video so the git home page looks good, and
all the features are ready."

## Current state

`README.md` is 59 lines with one image (`docs/images/logo.png`).

## Do

1. Read `README.md`, `docs/README.md` and `homepage/index.html` (the homepage's feature wording) for the feature list
   and voice. Wording: never say "Rune" (say terminal, desktop app, web app, phone app); Nexus runs on your own machine.
2. Structure: logo; one-line pitch; hero GIF; video (thumbnail linking to YouTube once 09 is published — GitHub does
   not play embedded YouTube; optionally an mp4 uploaded as a GitHub user-attachment for inline play); install
   (one command from `install.sh`); feature sections each with one screenshot or short GIF (desktop/web app,
   terminal, phone app, Manager voice, subagents, browser, code kernel); how it works diagram; docs links; licence.
3. Captures from a scratch Core seeded with a realistic demo project (`docs/development.md` mentions the
   `nexus-demo` seed), both dark and light where it helps; use the screenshot skills. GIFs ≤ ~8 s, ≤ ~5 MB each,
   960–1280 px wide (record frames with the Rune snap tooling or screen capture, convert with `ffmpeg` palette
   gif or use mp4/webp where GitHub supports it). Store under `docs/images/readme/`; keep total ≤ ~30 MB.
4. Use `<picture>` with `prefers-color-scheme` for dark/light variants of the hero image.

## Done when

README renders well on GitHub (check the pushed page in the browser, dark and light GitHub themes), all images load,
links work (`scripts/nexus check` link check), and the video link is in after 09.

## Status (2026-12-21)

In review on branch `readme-24` (not merged): README rewritten with logo, one-line pitch, dark/light `<picture>` hero
GIFs, the `<!-- video: added after step 09 -->` placeholder, install, feature sections with dark/light screenshots
(desktop/web app, terminal, phone app, Manager voice, subagents, browser, code kernel, plus 0.24 turn dots, resource
popovers and kernel details), how-it-works Mermaid diagram, docs links and licence note. Images live under
`docs/images/readme/` (about 4.9 MB total; GIFs 0.6–1.2 MB, 1280 px wide, ≤ 6.8 s). Captures used scratch cores under
`/private/tmp/readme24` (`nexus-demo` seed for desktop/terminal/phone/subagents/dots; the scripted Manager core for
Manager voice; the step-04 kernel-details capture and the promo browser-comments capture for the two surfaces the demo
seed has no live data for). The video embed waits for step 09.
