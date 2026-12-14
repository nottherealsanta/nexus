#!/usr/bin/env bash
# Re-render the Nexus demo end to end: sync footage, build the audio mix,
# check the composition, render 1920x1080 60 fps, and report the result.
#
#   ./render.sh            # delivery quality (CRF 18)
#   ./render.sh draft      # quick draft while iterating
#
# Requires Node >= 22.19 and ffmpeg on PATH.
set -euo pipefail
cd "$(dirname "$0")"

QUALITY="${1:-delivery}"
OUT="../renders/nexus-demo-1080p60.mp4"
CLI="npx --yes hyperframes@0.10.43"

mkdir -p assets/clips ../renders

# Footage is captured outside the project (and gitignored); copy it in so the
# project renders from assets/.
if compgen -G "../footage/clips/*.mp4" > /dev/null; then
  for f in ../footage/clips/*.mp4; do cp -f "$f" assets/clips/; done
fi

# A dark slate stands in for a not-yet-captured clip (the labelled card covers it).
if [ ! -f assets/clips/_placeholder.mp4 ]; then
  ffmpeg -hide_banner -loglevel error -f lavfi -i color=c=0x0B0B0B:s=1920x1080:r=60:d=20 \
    -c:v libx264 -preset veryfast -crf 32 -pix_fmt yuv420p -movflags +faststart \
    -y assets/clips/_placeholder.mp4
fi

# VO + music + SFX -> assets/mix.wav (ducked, faded, loudness-normalised).
node scripts/mix.mjs

# Composition gate: lint, runtime, layout, contrast, motion.
$CLI check

# Render. h264, CRF 18, 60 fps, AAC audio from assets/mix.wav.
$CLI render --quality "$QUALITY" --crf 18 --fps 60 --strict -o "$OUT"

echo
echo "== $OUT"
ffprobe -v error -show_entries format=duration,size:stream=codec_name,width,height,r_frame_rate,channels,bit_rate \
  -of default=noprint_wrappers=1 "$OUT"
