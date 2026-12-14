#!/bin/bash
# Synthesized transition SFX (Stable Audio SFX weights were not available). Run from audio/.
set -e
F="ffmpeg -y -v error"
O="-ar 48000 -ac 2"
mkdir -p sfx
$F -f lavfi -i "anoisesrc=d=1.2:c=pink:r=48000" -af "bandpass=f=1200:w=2,afade=t=in:d=0.6,afade=t=out:st=0.6:d=0.6,volume=2" $O sfx/whoosh_1.wav
$F -f lavfi -i "anoisesrc=d=0.7:c=white:r=48000" -af "highpass=f=800,lowpass=f=6000,afade=t=in:d=0.3,afade=t=out:st=0.3:d=0.4,volume=1.5" $O sfx/whoosh_2.wav
$F -f lavfi -i "aevalsrc='0.4*sin(2*PI*(200*t+150*t*t))+0.2*random(0)*t/2':d=2:s=48000" -af "afade=t=in:d=1.8,afade=t=out:st=1.9:d=0.1" $O sfx/riser_1.wav
$F -f lavfi -i "aevalsrc='0.5*sin(2*PI*(400*t+500*t*t))':d=1:s=48000" -af "afade=t=in:d=0.9,afade=t=out:st=0.95:d=0.05" $O sfx/riser_2.wav
$F -f lavfi -i "aevalsrc='0.9*sin(2*PI*(900*t))*exp(-80*t)+0.4*random(0)*exp(-120*t)':d=0.15:s=48000" $O sfx/click_1.wav
$F -f lavfi -i "aevalsrc='0.7*sin(2*PI*(1500*t))*exp(-60*t)':d=0.2:s=48000" $O sfx/click_2.wav
$F -f lavfi -i "aevalsrc='0.9*sin(2*PI*(55+80*exp(-12*t))*t)*exp(-4*t)+0.3*random(0)*exp(-30*t)':d=1.2:s=48000" $O sfx/impact_1.wav
$F -f lavfi -i "aevalsrc='0.8*sin(2*PI*(45+60*exp(-10*t))*t)*exp(-3*t)+0.5*random(0)*exp(-15*t)':d=1.5:s=48000" -af "lowpass=f=4000" $O sfx/impact_2.wav
