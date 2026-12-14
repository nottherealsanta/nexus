#!/bin/bash
# Generates 90 s v7 music candidates with ACE Music (sequential), starting from
# the track-3 (outrun aggressive arps) prompt in music3.sh.
set -e
A="/Applications/ACE Music.app/Contents/MacOS/acemusic"
OUT="$(cd "$(dirname "$0")/.." && pwd)/music/v7"
mkdir -p "$OUT"
"$A" service start
PROMPT="Instrumental, no vocals, no singing, no speech, no choir. Aggressive dark outrun, 128 BPM, relentless fast arpeggiated synth sequences, distorted bass, pounding electronic drums, gritty sawtooth leads, neon night-drive cyberpunk energy, strong build and explosive drop, lean midrange for voiceover"
gen(){ n=$1; seed=$2; "$A" run "$PROMPT" --duration 90 --seed "$seed" -o "$OUT/$n.wav" --format wav --json -q > "$OUT/$n.json"; }
gen 01_outrun_seed73 73
gen 02_outrun_seed173 173
gen 03_outrun_seed273 273
gen 04_outrun_seed373 373
"$A" service stop
