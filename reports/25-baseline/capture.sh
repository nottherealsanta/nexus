#!/usr/bin/env bash
# Capture the paired Rune / TUI baseline states against the seeded Core.
#   reports/25-baseline/capture.sh <root> [out-dir]
# <root> is the directory seed.sh wrote; out-dir defaults to this script's
# directory. Uses the screenshot skills' tools: TUI `--dump-frame --svg` plus
# headless Chromium, Rune `--realtime --at --size --theme light --snap` (plus
# `--script` for taps/keys). Never points at a real home, makes no provider calls.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
prime="$(cd "$here/../.." && pwd)"
root="${1:?usage: capture.sh <root> [out-dir]}"
out="${2:-$here}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
# shellcheck disable=SC1091
. "$root/env"
tui="$prime/nexus-tui/target/debug/nexus-tui"
rune="$prime/nexus-rune/target/debug/nexus-rune"
chrome="${CHROME:-$({ ls -d "$HOME"/Library/Caches/ms-playwright/chromium_headless_shell-*/chrome-headless-shell-mac-*/chrome-headless-shell 2>/dev/null || true; } | tail -1)}"
[ -x "$chrome" ] || chrome="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
[ -x "$chrome" ] || { echo "capture.sh: no headless Chromium; set CHROME" >&2; exit 2; }
tmp="$(mktemp -d /tmp/nexus25-capture.XXXXXX)"
trap 'rm -rf "$tmp"' EXIT

# shot_tui <state> <keys>: real shell against the real Core, 170x50 light.
shot_tui() {
  local state="$1" keys="${2:-}"
  rm -f "$BASELINE_HOME/tui.json"
  local dir="$tmp/$state-tui"
  mkdir -p "$dir"
  local args=(--light --dump-frame 170x50 --out "$dir" --name "$state-tui" --svg --open first)
  [ -n "$keys" ] && args+=(--keys "$keys")
  NEXUS10_HOME="$BASELINE_HOME" NEXUS_TUI_NO_START=1 NEXUS10_REDUCED_MOTION=1 \
    "$tui" "${args[@]}" >/dev/null
  "$chrome" --headless --disable-gpu --hide-scrollbars --allow-file-access-from-files \
    --window-size="$(( 170 * 84 / 10 + 1 )),$(( 50 * 18 + 1 ))" \
    --screenshot="$out/$state-tui.png" "file://$dir/$state-tui.svg" >/dev/null 2>&1
  echo "shot $out/$state-tui.png"
}

# shot_rune <state> <at> <script-json>: offscreen Rune at 1440x900 light.
shot_rune() {
  local state="$1" at="$2" script="$3"
  rm -f "$BASELINE_HOME/rune-layouts.json" "$BASELINE_HOME/rune-markdown-mode.json"
  printf '%s' "$script" > "$tmp/$state-rune.json"
  NEXUS10_HOME="$BASELINE_HOME" NEXUS_RUNE_SESSION="$BASELINE_SESSION" \
    "$rune" --realtime --at "$at" --size 1440x900 --theme light \
    --snap "$out/$state-rune.png" --script "$tmp/$state-rune.json" >/dev/null 2>&1
  echo "shot $out/$state-rune.png"
}

expanded_keys="alt+2 alt+h enter down down down enter down down down enter down enter"

# 1. Files sidebar with folders expanded
shot_tui files-expanded "$expanded_keys"
shot_rune files-expanded 6 '[{"t":1.0,"type":"tap","key":"Files"},{"t":1.8,"type":"tap","key":"assets"},{"t":2.6,"type":"tap","key":"docs"},{"t":3.4,"type":"tap","key":"src"},{"t":4.2,"type":"tap","key":"src/widgets"}]'

# 2. Source file open in an editor tab
shot_tui source-tab "$expanded_keys down down down enter"
shot_rune source-tab 4.5 '[{"t":1.0,"type":"tap","key":"Files"},{"t":1.8,"type":"tap","key":"src"},{"t":2.6,"type":"tap","key":"src/main.rs"}]'

# 3. Image tab
shot_tui image-tab "alt+2 alt+h enter down down enter"
shot_rune image-tab 7 '[{"t":1.0,"type":"tap","key":"Files"},{"t":1.8,"type":"tap","key":"assets"},{"t":2.6,"type":"tap","key":"assets/screenshot.png"}]'

# 4. Video tab (TUI shows the shared info card; Rune plays the clip)
shot_tui video-tab "alt+2 alt+h enter down enter"
shot_rune video-tab 7 '[{"t":1.0,"type":"tap","key":"Files"},{"t":1.8,"type":"tap","key":"assets"},{"t":2.6,"type":"tap","key":"assets/clip.mp4"}]'

# 5. Git status list with a diff tab open
shot_tui git-diff "ctrl+p git enter alt+h down down enter"
shot_rune git-diff 4.5 '[{"t":1.0,"type":"tap","key":"Git"},{"t":2.0,"type":"tap","key":"Changes-src/main.rs"}]'

# 6. Command palette
shot_tui command-palette "ctrl+p"
shot_rune command-palette 2.5 '[{"t":1.2,"type":"key","name":"p","cmd":true}]'

# 7. Rune only: Live Markdown with the paragraph at line 11 active (known gutter bug)
shot_rune live-markdown 6 '[{"t":1.0,"type":"tap","key":"Files"},{"t":1.8,"type":"tap","key":"docs"},{"t":2.6,"type":"tap","key":"docs/19-rune-ux.md"},{"t":3.6,"type":"tap","key":"md-live"},{"t":4.4,"type":"tap","key":"md-block:docs/19-rune-ux.md:5"}]'

# 8. TUI only: header with the Manager control visible
shot_tui header ""

echo "screenshots in $out"
