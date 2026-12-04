#!/usr/bin/env bash
cd "$(dirname "$0")/.."
S=$(cd "$1" && pwd)
for f in host-real host-fix; do [ -f "$S/$f.pid" ] && kill "$(cat "$S/$f.pid")" 2>/dev/null; done
if [ -f "$S/fix-core.port" ]; then
  # Only this harness's scripted Core: whatever listens on its port (uv's child), then the uv launcher.
  lsof -ti "tcp:$(cat "$S/fix-core.port")" -sTCP:LISTEN 2>/dev/null | xargs kill 2>/dev/null
  [ -f "$S/fix.pid" ] && kill "$(cat "$S/fix.pid")" 2>/dev/null
else pkill -f e2e/scripted_core.py 2>/dev/null; fi
RC=$(cat "$S/real-core.port" 2>/dev/null || echo 4811)
(cd ../nexus-core && NEXUS10_HOME="$S/home-real" NEXUS_PORT=$RC uv run nexus daemon stop >/dev/null 2>&1)
echo down
