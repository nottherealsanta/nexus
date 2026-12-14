#!/usr/bin/env bash
# Contact sheet of clips/*.mp4 (one frame each, at 40% of its length) -> clips/contact.png, and an ffprobe table.
set -euo pipefail
cd "$(dirname "$0")/../clips"
tmp=$(mktemp -d); frames=()
for f in [0-9]*.mp4; do
  d=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$f")
  ffmpeg -v error -y -ss "$(python3 -c "print($d*0.4)")" -i "$f" -frames:v 1 "$tmp/${f%.mp4}.png"
  frames+=("$tmp/${f%.mp4}.png")
  ffprobe -v error -select_streams v -show_entries stream=codec_name,width,height,r_frame_rate:format=duration -of csv=p=0 "$f" | tr '\n' ' ' | sed "s/^/$f /"; echo
done
../scripts/sheet.sh contact.png 3 640 "${frames[@]}"
rm -rf "$tmp"
