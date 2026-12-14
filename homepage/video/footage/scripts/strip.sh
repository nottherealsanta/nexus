#!/usr/bin/env bash
# strip.sh out.png clip... : 6 evenly spaced frames per clip (rows), 400 px wide, to check what each clip shows
set -euo pipefail
out=$1; shift; tmp=$(mktemp -d); rows=()
for f in "$@"; do
  d=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$f"); parts=()
  for i in 0 1 2 3 4 5; do ffmpeg -v error -y -ss "$(python3 -c "print($d*($i+0.5)/6)")" -i "$f" -frames:v 1 -vf scale=400:-1 "$tmp/$i.png"; parts+=("$tmp/$i.png"); done
  ffmpeg -v error -y $(printf -- '-i %s ' "${parts[@]}") -filter_complex "hstack=6" "$tmp/r$(basename "$f").png"; rows+=("$tmp/r$(basename "$f").png")
done
ffmpeg -v error -y $(printf -- '-i %s ' "${rows[@]}") -filter_complex "vstack=${#rows[@]}" "$out"
