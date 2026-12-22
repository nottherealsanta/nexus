# Nexus homepage and demo video

This folder holds two things:

1. **The website** for https://nexus.santa.build: static files (`index.html`, `style.css`, `page.js`, `fonts/`,
   `assets/`, `icons/`, `mark.svg`). No build step.
2. **The demo video**: the new 1:39 promo (plan 24/09). Master render on disk only, in `video/final/`
   (gitignored); the web version is committed for the GitHub README. Not on the site yet.

---

## 1. The website

| What | Where |
|---|---|
| Redesign (minimal, Rune-like, video centrepiece) | **branch `homepage-redesign`**, worktree `/Users/santa/repos/nexus-homepage` (HEAD `a1b6b1ed`). **Not merged to `main` yet**: `main`'s `homepage/` is still the old design. Merge it before deploying again. |
| Design tokens | Rune dark theme from `interface/theme.toml`: canvas `#0B0B0B`, panel `#1e1e1e`, raised `#242424`, text `#ffffff`, muted `#868c93`, accent `#e8a46e`, success `#8fc46a`. Fonts Allo + **OpenMono** (OFL, in `fonts/` on the branch). |
| Wording rules (user) | Never say "Rune" on the site or in the video; say terminal (TUI), desktop app, web app, phone app. Nexus runs **on your own machine**: Nexus Core runs in the background, clients connect to it and it keeps running when they close. Say "Nexus Core", never "server" (user, 2026-12-21). Never imply it's a cloud/remote service. |
| Video element | `<iframe id="demo">` in `index.html`: YouTube embed of https://youtu.be/0js2PR8X6_I via `youtube-nocookie.com` (user decision 2026-12-15; replaces the self-hosted R2 `<video>`). Deployed 2026-12-15. |

### Hosting (set up 2026-12-14; the user said **no deploys for now**)

- Site: container (Caddy, read-only) on the `app` VM at `127.0.0.1:8093`, behind Cloudflare tunnel `app`, proxied
  CNAME `nexus`. Built by hand (no deploy-on-push). Recorded in `../santa.build` commit `ffaf2e2` (**not pushed**).
- Video storage: R2 bucket `nexus-media`, public domain `media.santa.build`, CORS GET/HEAD + Range from
  `https://nexus.santa.build`. The `cf` CLI is on `build-box` (`ssh root@build-box`, `export PATH=/opt/node/bin:$PATH`).
  `cf r2 objects put` caps uploads at 300 MB, no cache-control option. A test object `nexus/test.txt` is still there.
- `scripts/deploy.sh [site-dir]` builds/starts the site container; `scripts/upload-media.sh <file> [key]` puts a file in R2.
- Rollback: on `app`, copy `/srv/apps/nexus/.env.prev` to `.env`, then `docker compose up -d`.

---

## 2. The demo video

The narrated walk-through (4:59.7, made 2026-12-22; plan [25/11](../plans/25-release/11-demo-video.md)) replaces the
1:39 promo; the page still embeds the published old video, https://youtu.be/0js2PR8X6_I, until the user publishes the new one and
swaps the embed (no deploys for now).

| File | What |
|---|---|
| `video/final/nexus-walkthrough-master.mp4` | Master, 1920×1080, 60 fps, H.264, 45 MB, with `nexus-walkthrough.srt` and `nexus-walkthrough-poster.png`. **Not in git** (gitignored). Upload this one (YouTube or R2). |
| `../docs/images/readme/nexus-walkthrough.mp4` | Web version for the GitHub README, 1920×1080, 30 fps, 16 MB; captions in `nexus-walkthrough.srt` |
| `../docs/images/readme/video-preview.gif` | 11.4 s silent trailer shown in the README, links to the mp4 |
| `~/nexus-film-demo/` (outside the repo) | Source: `script.md`, narration `vo/`, music `music/`, captures `cap/`, edit pipeline `pipeline/edit/` (`build_v4.py`, `timeline_v4.json`, `edit.py`), capture guide `HANDOFF-capture.md`, finals `cut/v4/` |

GitHub does not play a repo-hosted mp4 inline (it strips `<video>` and serves the file as a download). For an
inline player in the README, drag the mp4 into the README editor on github.com (it becomes a `user-attachments`
URL) and put that URL on its own line.
