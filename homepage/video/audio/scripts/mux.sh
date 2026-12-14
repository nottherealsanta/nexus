#!/bin/bash
# Mux renders/master_<style>.mp4 (video copy) + audio/mixes/mix_<music>_<voice>.wav (AAC 256k) -> renders/final/NN_<style>_<music>_<voice>.mp4.
# Skips combos whose master does not exist yet; safe to re-run.
V="$(cd "$(dirname "$0")/../.." && pwd)"
mkdir -p "$V/renders/final"
dur() { ffprobe -v error -select_streams "$2" -show_entries stream=duration -of csv=p=0 "$1"; }
n=0
while read -r style music voice; do
  n=$((n+1)); NN=$(printf %02d $n)
  m="$V/renders/master_$style.mp4"; a="$V/audio/mixes/mix_${music}_${voice}.wav"
  out="$V/renders/final/${NN}_${style}_${music}_${voice}.mp4"
  [ -f "$m" ] || { echo "$NN $style $music $voice: SKIP (no master)"; continue; }
  [ -f "$a" ] || { echo "$NN $style $music $voice: SKIP (no mix)"; continue; }
  ffmpeg -nostdin -y -v error -i "$m" -i "$a" -map 0:v:0 -map 1:a:0 -c:v copy -c:a aac -b:a 256k -ar 48000 -t 145.78125 -movflags +faststart "$out" || { echo "$NN: FAIL mux"; continue; }
  vd=$(dur "$out" v:0); ad=$(dur "$out" a:0)
  if python3 -c "import sys; sys.exit(0 if abs($vd-$ad) <= 0.020 else 1)"; then echo "$NN $style $music $voice: OK v=$vd a=$ad"; else echo "$NN $style $music $voice: MISMATCH v=$vd a=$ad"; fi
done <<'LIST'
leaf c nina
leaf d jon
507 c nina
507 e maya
506 b sofia
506 a nina
528 d jon
528 b maya
503 e jon
503 a sofia
LIST
