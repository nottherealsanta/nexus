#!/usr/bin/env bash
# Tile images into a contact sheet:  sheet.sh out.png COLS CELL_WIDTH img1.png img2.png ...
# Cells keep their aspect ratio (padded to the tallest) so desktop and phone frames can share a sheet.
set -euo pipefail
out=$1; cols=$2; w=$3; shift 3
n=$#; rows=$(( (n + cols - 1) / cols ))
inputs=(); for f in "$@"; do inputs+=(-i "$f"); done
h=$(( w * 9 / 16 ))
ff=""; for ((i=0; i<n; i++)); do
  ff+="[$i:v]scale=$w:$h:force_original_aspect_ratio=decrease,pad=$w:$h:(ow-iw)/2:(oh-ih)/2:color=0x111111[v$i];"
  tiles+="[v$i]"
done
ffmpeg -v error -y "${inputs[@]}" -filter_complex "${ff}${tiles}xstack=inputs=$n:layout=$(
  for ((i=0; i<n; i++)); do printf '%s' "$(( (i % cols) * w ))_$(( (i / cols) * h ))"; [ $i -lt $((n-1)) ] && printf '|'; done
)" -frames:v 1 "$out"
