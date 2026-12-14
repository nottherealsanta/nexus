#!/usr/bin/env node
// Build the film's mixed audio track: VO placed per scene, music ducked under
// each VO window and faded out over the last 2 s, sparse SFX, then two-pass
// loudness normalisation to -15 LUFS / -1.5 dBTP.
//
// Reads ../timeline.json (film/) (scene + VO + SFX timings), ../audio/** and writes
// film/audio/mix.wav. Run from anywhere; paths are relative to this project.

import { spawnSync } from "node:child_process";
import { readFileSync, mkdirSync, existsSync, unlinkSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const project = resolve(here, "..");
const video = resolve(project, "..");
const timeline = JSON.parse(readFileSync(join(project, "timeline.json"), "utf8"));
// Real VO durations from the files (audio/vo/durations.json is stale).
const voDurations = {};
for (const sc of timeline.scenes) {
  const p = spawnSync("ffprobe", ["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", join(video, "audio/vo", `${sc.vo}.wav`)], { encoding: "utf8" });
  voDurations[sc.vo] = parseFloat(p.stdout);
}

const DUR = timeline.duration;
const FADE = timeline.music.fadeOut;
const DUCK = Math.pow(10, timeline.music.duckDb / 20);
const RAMP = timeline.music.duckRamp;

const tmp = join(project, ".mix-raw.wav");
const out = join(project, "audio/mix.wav");
mkdirSync(join(project, "audio"), { recursive: true });

function run(args, label) {
  const r = spawnSync("ffmpeg", ["-hide_banner", "-nostdin", "-y", ...args], {
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024
  });
  if (r.status !== 0) {
    console.error(`ffmpeg failed (${label})\n${r.stderr}`);
    process.exit(r.status || 1);
  }
  return r.stderr;
}

const inputs = [];
const filters = [];
let fileCount = 0;

timeline.scenes.forEach((scene) => {
  const wav = join(video, "audio/vo", `${scene.vo}.wav`);
  if (!existsSync(wav)) throw new Error(`missing VO ${wav}`);
  const start = scene.start + scene.voOffset;
  const ms = Math.round(start * 1000);
  const dur = voDurations[scene.vo];
  if (start + dur > scene.start + scene.duration + 0.001) {
    console.warn(`VO ${scene.vo} runs ${(start + dur - scene.start - scene.duration).toFixed(2)}s past its scene`);
  }
  const idx = fileCount++;
  inputs.push("-i", wav);
  filters.push(`[${idx}:a]aformat=sample_rates=48000:channel_layouts=stereo,volume=0.9,adelay=${ms}:all=1[vo${scene.vo}]`);
});

// Music with a ducked gain envelope under the voice.
const idxMusic = fileCount++;
inputs.push("-i", join(video, "audio/music.wav"));

const windows = timeline.scenes.map((s) => {
  const a = s.start + s.voOffset - 0.06;
  const b = s.start + s.voOffset + voDurations[s.vo] + 0.14;
  return [a, b];
});
const terms = windows.map(([a, b], i) => {
  const duck = timeline.scenes[i].duckDb == null ? DUCK : Math.pow(10, timeline.scenes[i].duckDb / 20);
  return `${(1 - duck).toFixed(4)}*clip((t-${a.toFixed(5)})/${RAMP},0,1)*clip((${b.toFixed(5)}-t)/${RAMP},0,1)`;
});
// ffmpeg's max() takes two arguments, so nest it.
const deepest = terms.reduce((a, b) => `max(${a},${b})`);
const gainExpr = `1-${deepest}`;
const fadeStart = (DUR - FADE).toFixed(5);
filters.push(
  `[${idxMusic}:a]aformat=sample_rates=48000:channel_layouts=stereo,` +
    `atrim=0:${DUR},asetpts=PTS-STARTPTS,` +
    `volume='${gainExpr}':eval=frame,` +
    `afade=t=out:st=${fadeStart}:d=${FADE}[music]`
);

timeline.sfx.forEach((hit, i) => {
  const file = join(video, "audio/sfx", hit.file);
  if (!existsSync(file)) throw new Error(`missing SFX ${file}`);
  const idx = fileCount++;
  inputs.push("-i", file);
  const ms = Math.round(hit.t * 1000);
  filters.push(`[${idx}:a]aformat=sample_rates=48000:channel_layouts=stereo,volume=${hit.gain},adelay=${ms}:all=1[fx${i}]`);
});

const mixLabels = timeline.scenes.map((s) => `[vo${s.vo}]`).concat("[music]");
timeline.sfx.forEach((_, i) => mixLabels.push(`[fx${i}]`));
filters.push(
  `${mixLabels.join("")}amix=inputs=${mixLabels.length}:normalize=0:dropout_transition=0,` +
    `alimiter=limit=0.84:level=disabled,aresample=48000[mix]`
);

console.log(`mixing ${mixLabels.length} tracks, ${DUR}s …`);
run(
  [...inputs, "-filter_complex", filters.join(";"), "-map", "[mix]", "-ar", "48000", "-ac", "2", "-c:a", "pcm_f32le", tmp],
  "mix"
);

// Two-pass loudnorm: measure, then apply linear gain + true-peak limit.
const measure = run(["-i", tmp, "-af", `loudnorm=I=-15:TP=-1.5:LRA=11:print_format=json`, "-f", "null", "-"], "measure");
const json = JSON.parse(measure.slice(measure.lastIndexOf("{"), measure.lastIndexOf("}") + 1));
console.log(`measured: ${json.input_i} LUFS, TP ${json.input_tp} dBTP, LRA ${json.input_lra}`);

run(
  [
    "-i", tmp,
    "-af",
    `loudnorm=I=-15:TP=-1.5:LRA=11:measured_I=${json.input_i}:measured_TP=${json.input_tp}:measured_LRA=${json.input_lra}:measured_thresh=${json.input_thresh}:offset=${json.target_offset}:linear=true,` +
      `alimiter=limit=0.84:level=disabled,aresample=48000`,
    "-ar", "48000", "-ac", "2", "-c:a", "pcm_s24le", out
  ],
  "normalise"
);

const final = run(["-i", out, "-af", "ebur128=peak=true", "-f", "null", "-"], "verify");
const tail = final.slice(final.lastIndexOf("Summary:"), final.length);
console.log(tail.trim());
console.log(`wrote ${out}`);
unlinkSync(tmp);
