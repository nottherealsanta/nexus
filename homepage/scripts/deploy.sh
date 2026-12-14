#!/usr/bin/env bash
# Deploy the static Nexus homepage to https://nexus.santa.build (container on the `app` VM).
#
# Usage: deploy.sh [site-dir]
#   site-dir defaults to the homepage directory containing this script's parent. Only index.html,
#   style.css, page.js, mark.svg, fonts/, assets/ and icons/ are copied (never video/ or workspace files).
#   SANTA_BUILD=<path to the santa.build repo> (default ~/repos/santa.build) supplies nexus/{Dockerfile,Caddyfile,compose.yaml}.
#
# What it does (the santa.build "deployed by hand" flow, see its AGENTS.md):
#   1. stage the site files + the santa.build nexus/ build context, tar it to `app` (via build-box jump host)
#   2. docker build santa-build/nexus:<tag>  (tag = nexus git short SHA + timestamp)
#   3. write /srv/apps/nexus/.env (keeps .env.prev for rollback), `docker compose up -d`, check /healthz
# Rollback: on app, copy /srv/apps/nexus/.env.prev to .env and run `sudo -u runner docker compose up -d`.
# Redeploy after changing the page or the video URL: run this script again. No snapshot/tunnel/DNS changes.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
src=$(cd "${1:-$here/..}" && pwd)
sb=${SANTA_BUILD:-$HOME/repos/santa.build}
target=${APP_HOST:-santa@192.168.0.128}
jump=${JUMP_HOST:-root@build-box}
sha=$(git -C "$src" rev-parse --short HEAD 2>/dev/null || echo nogit)
tag=$sha-$(date +%Y%m%d%H%M%S)

[ -f "$src/index.html" ] || { echo "no index.html in $src" >&2; exit 1; }
stage=$(mktemp -d); trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/site"
cp "$sb"/nexus/{Dockerfile,Caddyfile,compose.yaml} "$stage/"
for f in index.html style.css page.js mark.svg fonts assets icons; do
  [ -e "$src/$f" ] && cp -R "$src/$f" "$stage/site/"
done

ssh_app=(ssh -J "$jump" "$target")
COPYFILE_DISABLE=1 tar -C "$stage" -cf - . | "${ssh_app[@]}" "set -e; d=\$HOME/build/nexus; rm -rf \$d; mkdir -p \$d; tar -C \$d -xf -; cd \$d; docker build -q -t santa-build/nexus:$tag ."
"${ssh_app[@]}" "set -e; d=\$HOME/build/nexus; sudo mkdir -p /srv/apps/nexus; sudo chown runner: /srv/apps/nexus
  sudo cp \$d/compose.yaml /srv/apps/nexus/compose.yaml
  [ -f /srv/apps/nexus/.env ] && sudo cp /srv/apps/nexus/.env /srv/apps/nexus/.env.prev || true
  echo TAG=$tag | sudo tee /srv/apps/nexus/.env >/dev/null; sudo chown runner: /srv/apps/nexus/.env /srv/apps/nexus/compose.yaml
  cd /srv/apps/nexus && sudo -u runner docker compose up -d
  for i in 1 2 3 4 5 6 7 8 9 10; do curl -fsS http://127.0.0.1:8093/healthz >/dev/null && echo healthy && exit 0; sleep 2; done; echo 'health check failed' >&2; exit 1"
echo "deployed santa-build/nexus:$tag -> https://nexus.santa.build"
