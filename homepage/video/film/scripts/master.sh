#!/bin/bash
# master.sh <style> [scene ids...|concat]   Resumable full-film picture master (no audio), one encoded chunk per scene.
#   chunks: film/chunks/<style>/<scene>.mp4 (a chunk is only moved into place when complete)
#   master.sh 507            render every missing chunk, then concat -> ../renders/master_507.mp4
#   master.sh 507 s03 s04    render only those chunks (no concat)
#   master.sh 507 concat     concat existing chunks
set -eu
export PATH=/opt/homebrew/bin:$PATH
cd "$(dirname "$0")/.."
style=$1; shift || true
[ -x render ] || clang++ -std=c++20 -O3 -ffp-contract=fast -fno-math-errno src/render.cpp -o render
mkdir -p chunks/$style ../renders
scenes=$(python3 -c "import json;print(' '.join(s['id'] for s in json.load(open('timeline.json'))['scenes']))")
frames() { python3 -c "
import json;s=[x for x in json.load(open('timeline.json'))['scenes'] if x['id']=='$1'][0]
print(round((s['start']+s['duration'])*60)-round(s['start']*60))"; }
do_concat() {
  : > chunks/$style/list.txt
  for s in $scenes; do echo "file '$s.mp4'" >> chunks/$style/list.txt; done
  ffmpeg -v error -y -f concat -safe 0 -i chunks/$style/list.txt -c copy -movflags +faststart ../renders/master_$style.mp4
  ffprobe -v error -count_frames -select_streams v:0 -show_entries stream=nb_read_frames,r_frame_rate,duration -of csv=p=0 ../renders/master_$style.mp4
}
if [ "${1:-}" = concat ]; then do_concat; exit 0; fi
todo=${*:-$scenes}
for s in $todo; do
  [ -f chunks/$style/$s.mp4 ] && continue
  n=$(frames $s)
  ./render . $style $s 0 $(python3 -c "print($n/60)") ${SPP:-10} 2>chunks/$style/$s.log | ffmpeg -v error -y -f rawvideo -pix_fmt rgb24 -s 1920x1080 -framerate 60 -i - \
    -vf "scale=in_range=full:out_range=limited:out_color_matrix=bt709,format=yuv420p" -c:v libx264 -preset medium -crf 16 -profile:v high -g 60 -r 60 -fps_mode cfr \
    -colorspace bt709 -color_primaries bt709 -color_trc bt709 -an chunks/$style/$s.part.mp4
  got=$(ffprobe -v error -count_frames -select_streams v:0 -show_entries stream=nb_read_frames -of csv=p=0 chunks/$style/$s.part.mp4)
  [ "$got" = "$n" ] || { echo "chunk $s: $got frames, expected $n" >&2; exit 1; }
  mv chunks/$style/$s.part.mp4 chunks/$style/$s.mp4
  echo "$style $s done ($n frames) $(date +%T)"
done
if [ -z "${*:-}" ]; then do_concat; fi
