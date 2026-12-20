# Nexus homepage and demo video

This folder holds two things:

1. **The website** for https://nexus.santa.build: static files (`index.html`, `style.css`, `page.js`, `fonts/`,
   `assets/`, `icons/`, `mark.svg`). No build step.
2. **The demo video** (`video/`): the previous demo's pipeline code and final render are kept here; all other
   old-video assets (footage, audio, caches, intermediate renders, script) were removed. **The new video is in
   progress** (`~/nexus-film-v2`).

---

## 1. The website

| What | Where |
|---|---|
| Redesign (minimal, Rune-like, video centrepiece) | **branch `homepage-redesign`**, worktree `/Users/santa/repos/nexus-homepage` (HEAD `a1b6b1ed`). **Not merged to `main` yet**: `main`'s `homepage/` is still the old design. Merge it before deploying again. |
| Design tokens | Rune dark theme from `interface/theme.toml`: canvas `#0B0B0B`, panel `#1e1e1e`, raised `#242424`, text `#ffffff`, muted `#868c93`, accent `#e8a46e`, success `#8fc46a`. Fonts Allo + **OpenMono** (OFL, in `fonts/` on the branch). |
| Wording rules (user) | Never say "Rune" on the site or in the video; say terminal (TUI), desktop app, web app, phone app. Nexus runs **on your own machine** as a server: clients connect to it and it keeps running when they close. Never imply it's a cloud/remote service. |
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

Nothing from the previous demo is kept in this repository (user decision 2026-12-20: the video is redone from
scratch; code, renderer and final render were all deleted). The page still embeds the published old video,
https://youtu.be/0js2PR8X6_I, until the new one replaces it. The new video is planned in
[plans/24-release/](../plans/24-release/README.md).
