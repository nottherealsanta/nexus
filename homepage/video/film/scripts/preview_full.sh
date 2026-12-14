#!/bin/bash
# preview_full.sh <style> <out.mp4> [width height spp]   Full film at 30 fps (every 2nd frame).
# Audio: $AUDIO if set, else the newest mix in ../audio/mix, else the voice preview.
set -eu
cd "$(dirname "$0")/.."
style=$1; out=$2; w=${3:-960}; h=${4:-540}; spp=${5:-3}
[ -x render ] || clang++ -std=c++20 -O3 -ffp-contract=fast -fno-math-errno src/render.cpp -o render
if [ -z "${AUDIO:-}" ]; then
  if [ -f ../audio/mix/v7d_jon_cheerful_outrun.wav ]; then AUDIO=../audio/mix/v7d_jon_cheerful_outrun.wav
  elif [ -f ../audio/mix/v7c_jon_cheerful_outrun.wav ]; then AUDIO=../audio/mix/v7c_jon_cheerful_outrun.wav
  elif [ -f ../audio/mix/v7b_jon_cheerful_outrun.wav ]; then AUDIO=../audio/mix/v7b_jon_cheerful_outrun.wav
  elif [ -f ../audio/mix/v7_jon_cheerful_outrun.wav ]; then AUDIO=../audio/mix/v7_jon_cheerful_outrun.wav
  elif [ -f ../audio/mix/v6_jon_cheerful_outrun.wav ]; then AUDIO=../audio/mix/v6_jon_cheerful_outrun.wav
  elif [ -f ../audio/mix/v6_jon_cheerful_ebm.wav ]; then AUDIO=../audio/mix/v6_jon_cheerful_ebm.wav
  elif [ -f ../audio/mix/v5_jon_cheerful_ebm.wav ]; then AUDIO=../audio/mix/v5_jon_cheerful_ebm.wav
  elif [ -f ../audio/mix/v4_jon_cheerful_ebm.wav ]; then AUDIO=../audio/mix/v4_jon_cheerful_ebm.wav
  elif [ -f ../audio/mix/v3_jon_mixed_ebm.wav ]; then AUDIO=../audio/mix/v3_jon_mixed_ebm.wav
  elif [ -f ../audio/vo/jon_cheerful_v23/preview.wav ]; then AUDIO=../audio/vo/jon_cheerful_v23/preview.wav
  else AUDIO=../audio/vo/jon_mixed_v21/preview.wav; fi
fi
export NEXUS_TEX_MAX=${NEXUS_TEX_MAX:-1920}
python3 - "$style" "$w" "$h" "$spp" <<'P' | ffmpeg -v error -y -f rawvideo -pix_fmt rgb24 -s ${w}x${h} -framerate 30 -i - -i "$AUDIO" \
  -vf "scale=in_range=full:out_range=limited:out_color_matrix=bt709,format=yuv420p" -c:v libx264 -preset fast -crf 22 -r 30 -colorspace bt709 -c:a aac -b:a 160k -ar 48000 -shortest -movflags +faststart "$out"
import json, subprocess, sys, os
style, w, h, spp = sys.argv[1:5]
tl = json.load(open("timeline.json"))
env = dict(os.environ, STEP="2")
for s in tl["scenes"]:
    a, b = round(s["start"] * 60), round((s["start"] + s["duration"]) * 60)
    sys.stderr.write("scene %s frames %d\n" % (s["id"], b - a))
    subprocess.run(["./render", ".", style, s["id"], "0", str((b - a) / 60), spp, w, h], env=env, stdout=sys.stdout.buffer, check=True)
sys.stdout.flush()
P
