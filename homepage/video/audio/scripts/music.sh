#!/bin/bash
# Generates music candidates with ACE Music (sequential).
set -e
A="/Applications/ACE Music.app/Contents/MacOS/acemusic"
"$A" service start
gen(){ n=$1; seed=$2; shift 2; "$A" run "$*" --duration 150 --seed $seed -o music_$n.wav --format wav --json -q > music_$n.json; }
gen a 11 "Instrumental, no vocals. Upbeat energetic synthwave, 126 BPM, driving four-on-the-floor drums, punchy bassline, bright catchy arpeggiated synth lead hook, builds and drops, fast-paced, uplifting"
gen b 22 "Instrumental, no vocals. Energetic future garage and house, 124 BPM, driving drums with crisp hi-hats, bright plucky synth hook, pumping bass, big build-ups and drops, fast-paced, optimistic tech product launch"
gen c 33 "Instrumental, no vocals. Upbeat progressive house, 128 BPM, driving kick, rolling bass, bright catchy synth melody, risers and energetic drops, fast-paced, euphoric"
"$A" service stop
