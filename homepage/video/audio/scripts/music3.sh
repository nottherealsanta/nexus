#!/bin/bash
# Generates synth/cyberpunk music candidates v3 with ACE Music (sequential).
set -e
A="/Applications/ACE Music.app/Contents/MacOS/acemusic"
OUT="$(cd "$(dirname "$0")/.." && pwd)/music/v3"
mkdir -p "$OUT"
"$A" service start
gen(){ n=$1; seed=$2; shift 2; "$A" run "$*" --duration 150 --seed $seed -o "$OUT/$n.wav" --format wav --json -q > "$OUT/${n%.wav}.json"; }
gen 01_darksynth_industrial 71 "Instrumental, no vocals, no singing, no speech, no choir. Dark driving darksynth and industrial electronic, 122 BPM, gritty distorted analog bass, hard mechanical kick and metallic percussion, ominous detuned arpeggiated synth sequence, tense industrial atmosphere, huge aggressive drop, cinematic cyberpunk, spacious mids for voiceover"
gen 02_cyberpunk_midtempo_bass 72 "Instrumental, no vocals, no singing, no speech, no choir. Cyberpunk midtempo bass, 124 BPM, heavy distorted reese and growling bass, punchy glitchy half-time drums, dark neon synth stabs, glitchy arpeggio textures, massive bass drop, ominous futuristic, clean mids leaving room for voiceover"
gen 03_outrun_aggressive_arps 73 "Instrumental, no vocals, no singing, no speech, no choir. Aggressive dark outrun, 128 BPM, relentless fast arpeggiated synth sequences, distorted bass, pounding electronic drums, gritty sawtooth leads, neon night-drive cyberpunk energy, strong build and explosive drop, lean midrange for voiceover"
gen 04_dark_electro_ebm 74 "Instrumental, no vocals, no singing, no speech, no choir. Dark electro EBM, 126 BPM, pounding industrial drum machine, aggressive sequenced saw bass, robotic staccato synth riffs, cold analog noise, stomping cyberpunk club groove, big breakdown and drop, sparse mids for voiceover"
gen 05_cinematic_cyber_trailer 75 "Instrumental, no vocals, no singing, no speech, no choir. Cinematic cyberpunk trailer hybrid, 120 BPM, deep pulsing synth bass, tight programmed drums, hybrid orchestral hits and braams, rising arpeggiated synth ostinato, tension build into a huge epic drop, dark futuristic, controlled mids for voiceover"
"$A" service stop
