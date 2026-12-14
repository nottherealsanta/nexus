#!/bin/bash
# render_style.sh <style id> <scene> <from s> <to s> <out.mp4> [spp]
# Renders a scene range (scene-local seconds) and muxes the matching slice of audio/mix.wav.
set -eu
cd "$(dirname "$0")/.."
style=$1; scene=$2; from=$3; to=$4; out=$5; spp=${6:-10}
[ -x render ] || clang++ -std=c++20 -O3 -ffp-contract=fast -fno-math-errno src/render.cpp -o render
start=$(python3 -c "import json;print([s for s in json.load(open('timeline.json'))['scenes'] if s['id']=='$scene'][0]['start'])")
a=$(python3 -c "print($start+$from)"); d=$(python3 -c "print($to-$from)")
./render . "$style" "$scene" "$from" "$to" "$spp" 2>render_$style.log | ffmpeg -v error -y -f rawvideo -pix_fmt rgb24 -s 1920x1080 -framerate 60 -i - \
  -ss "$a" -t "$d" -i audio/mix.wav \
  -vf "scale=in_range=full:out_range=limited:out_color_matrix=bt709,format=yuv420p" -c:v libx264 -preset slow -crf 16 -profile:v high -r 60 -fps_mode cfr \
  -colorspace bt709 -color_primaries bt709 -color_trc bt709 -c:a aac -b:a 192k -ar 48000 -shortest -movflags +faststart "$out"
tail -1 render_$style.log
