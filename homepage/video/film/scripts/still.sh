#!/bin/bash
# still.sh <style> <scene> <seconds> <out.png> [spp]
cd "$(dirname "$0")/.."
./render . "$1" "$2" "$3" "$(python3 -c "print($3+0.0084)")" "${5:-6}" 2>/dev/null | ffmpeg -v error -y -f rawvideo -pix_fmt rgb24 -s 1920x1080 -i - -frames:v 1 "$4"
