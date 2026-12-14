#!/bin/bash
set -e
A="/Applications/ACE Music.app/Contents/MacOS/acemusic"
"$A" service start
gen(){ n=$1; seed=$2; shift 2; "$A" run "$*" --duration 150 --seed $seed -o music_$n.wav --format wav --json -q > music_$n.json; }
gen d 44 "Instrumental, no vocals. Funky nu-disco, 118 BPM, groovy slap bass, punchy brass stabs, tight disco drums with open hi-hats, bright catchy guitar and synth hook, fast-paced, upbeat, feel-good"
gen e 55 "Instrumental, no vocals. Liquid drum and bass, 172 BPM, fast rolling breakbeat, deep sub bass, bright lush pads, catchy melodic synth hook, energetic, uplifting, fast-paced"
"$A" service stop
