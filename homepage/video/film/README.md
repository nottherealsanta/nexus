# Nexus film renderer (C++)

CPU ray tracer for the Nexus demo film, built from the cpp-3d-styles skill (study #507 strip-light reflections,
eased motion, shoulder tonemap). Footage plays as emissive textures on glossy slabs (bicubic when magnified,
mip-filtered otherwise); thin-lens depth of field; glossy floor reflections; bloom on glowing layers.

- `timeline.json`: the whole film. `scenes[]` (start/duration/vo/footage), `captions[]` (global seconds, `*accent*`),
  `music`, `sfx`. A scene with `objects` + `camera` is authored (only `s02` so far); others list `footage`.
  - object types: `screen` (size, clips[{clip,at,dur,in}], bez, rad), `text`, `node`, `line`; props `p` (pos), `r` (deg),
    `s`, `a`, `draw`, `pts` are constants or `{"keys":[{"t","v","e"}]}` (e: inout|lin|out|in|back|hold).
  - camera keys: world `{eye, look, width}` or `{focus:<screen id>, uv:[u,v], srcw:<source px across frame>, yaw, pitch}`.
- `styles.json`: the look as a parameter (`507`, `506`, `528`, `503`).
- Build: `clang++ -std=c++20 -O3 -ffp-contract=fast -fno-math-errno src/render.cpp -o render`
- Render: `scripts/render_style.sh <style> <scene> <from s> <to s> <out.mp4> [spp]` (scene-local seconds, muxes audio)
- Still: `scripts/still.sh <style> <scene> <s> <out.png> [spp]`
- Audio: `node scripts/mix.mjs` writes `audio/mix.wav` (-15 LUFS; probes real VO durations).
- `vendor/stb_truetype.h` is public domain.
