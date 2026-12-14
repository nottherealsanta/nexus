#!/bin/bash
# Mux the v7 film master with the v7 mix:
#   audio/scripts/mux.sh [style] [mix.wav]
# -> renders/final/nexus-demo-1080p60.mp4  (h264 copy + AAC 256k, faststart)
# -> renders/final/nexus-demo-1080p60.webm (VP9 + Opus)
# Duration is cut to the mix duration.
set -eu
export PATH=/opt/homebrew/bin:$PATH
V="$(cd "$(dirname "$0")/../.." && pwd)"
style=${1:-507}
mix=${2:-"$V/audio/mix/v7d_jon_cheerful_outrun.wav"}
master="$V/renders/master_${style}.mp4"
outdir="$V/renders/final"
mp4="$outdir/nexus-demo-1080p60.mp4"
webm="$outdir/nexus-demo-1080p60.webm"
[ -f "$master" ] || { echo "missing master: $master" >&2; exit 1; }
[ -f "$mix" ] || { echo "missing mix: $mix" >&2; exit 1; }
mkdir -p "$outdir"
dur=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$mix")
echo "muxing master=$master mix=$mix duration=$dur"

ffmpeg -nostdin -y -v error -i "$master" -i "$mix" \
  -map 0:v:0 -map 1:a:0 -c:v copy -c:a aac -b:a 256k -ar 48000 \
  -t "$dur" -movflags +faststart "$mp4"

ffmpeg -nostdin -y -v error -i "$master" -i "$mix" \
  -map 0:v:0 -map 1:a:0 \
  -c:v libvpx-vp9 -b:v 0 -crf 30 -row-mt 1 -tile-columns 2 -deadline good -cpu-used 2 -g 120 \
  -pix_fmt yuv420p -colorspace bt709 -color_primaries bt709 -color_trc bt709 \
  -c:a libopus -b:a 160k -ar 48000 -t "$dur" "$webm"

for f in "$mp4" "$webm"; do
  vd=$(ffprobe -v error -select_streams v:0 -show_entries stream=duration -of csv=p=0 "$f")
  ad=$(ffprobe -v error -select_streams a:0 -show_entries stream=duration -of csv=p=0 "$f")
  echo "$(basename "$f"): video=$vd audio=$ad"
done