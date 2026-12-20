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
