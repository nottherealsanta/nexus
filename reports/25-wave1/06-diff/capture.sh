#!/usr/bin/env bash
# Capture the 06 diff viewer screenshots (Rune only) against a seeded scratch Core.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
prime="$(cd "$here/../../.." && pwd)"
root="${1:?usage: capture.sh <root>}"
# shellcheck disable=SC1091
. "$root/env"
rune="$prime/nexus-rune/target/debug/nexus-rune"
tmp="$(mktemp -d /tmp/nexus25-06-shot.XXXXXX)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$here"

shot() {
  local state="$1" theme="$2" size="$3" style="$4" at="$5" script="$6"
  rm -f "$BASELINE_HOME/rune-layouts.json" "$BASELINE_HOME/rune-markdown-mode.json" "$BASELINE_HOME/rune-diff-style.json"
  [ "$style" = inline ] && printf '{"style":"inline"}' > "$BASELINE_HOME/rune-diff-style.json"
  [ "$style" = split ] && printf '{"style":"side_by_side"}' > "$BASELINE_HOME/rune-diff-style.json"
  printf '%s' "$script" > "$tmp/$state-$theme.json"
  NEXUS10_HOME="$BASELINE_HOME" NEXUS_RUNE_SESSION="$BASELINE_SESSION" \
    "$rune" --realtime --at "$at" --size "$size" --theme "$theme" \
    --snap "$here/$state-$theme.png" --script "$tmp/$state-$theme.json" >/dev/null 2>&1
  echo "shot $here/$state-$theme.png"
}

open_long='[{"t":1.0,"type":"tap","key":"Git"},{"t":2.0,"type":"tap","key":"Changes-src/long.rs"}]'
side='[{"t":1.0,"type":"tap","key":"Git"},{"t":2.0,"type":"tap","key":"Changes-src/long.rs"},{"t":3.2,"type":"tap","key":"diff-next"}]'
expanded='[{"t":1.0,"type":"tap","key":"Git"},{"t":2.0,"type":"tap","key":"Changes-src/long.rs"},{"t":3.2,"type":"tap","key":"diff-expand-0-0-0-0-all"}]'
tool='[{"t":1.2,"type":"tap","key":"group:tool:call_edit:toggle"},{"t":2.4,"type":"tap","key":"tool:call_edit:open-diff"}]'
changes='[{"t":1.2,"type":"tap","key":"group:tool:call_4:toggle"},{"t":2.4,"type":"tap","key":"group:tool:call_4:changes"}]'

for theme in light dark; do
  shot side-by-side "$theme" 1440x900 split 5 "$side"
  shot inline "$theme" 1440x900 inline 5 "$open_long"
  shot expanded "$theme" 1440x900 split 5.5 "$expanded"
  shot tool-edit "$theme" 1440x900 split 6 "$tool"
  shot multi-file "$theme" 1440x900 split 6 "$changes"
  shot narrow "$theme" 860x760 split 5 "$open_long"
done
