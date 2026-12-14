#!/bin/bash
# Four-style proof of scene 2 local 2.3-12.3 (same camera and timing in every style).
cd "$(dirname "$0")/.."
for s in 507 506 528 503; do
  /usr/bin/time -p scripts/render_style.sh $s s02 2.3 12.3 ../renders/style_$s.mp4 10 2>&1 | tail -5
done
