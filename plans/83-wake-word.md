# 83 — `nexus-wake`: offline "Nexus" / "Hey Nexus" wake word on Core ML

State: **Phase 6 live-tested; integration checks pending; wake acknowledgement Core/interface support landed on a branch** (started 2026-12-15; gates 1–5 passed). Each phase has a gate; the next phase starts only when the gate's
evidence is recorded here.

## Outcome

A new component repository `nexus-wake`, pinned in Prime as a submodule, containing:

1. `training/`: an offline Python (uv) pipeline that trains two wake-word models, `nexus` and `hey_nexus`, on this
   Mac (Apple M6, 32 GB, macOS 27, MPS) and exports them as Core ML `.mlpackage` / compiled `.mlmodelc`.
2. Rust library crate `nexus-wake`: 16 kHz mono PCM in → detection events out; inference through Core ML
   (`objc2-core-ml`). Never ONNX Runtime, never Python at runtime.
3. Wake word in the clients (user decision 2026-12-16, replacing the menu-bar app `nexus-wake-app`): the TUI and
   Rune desktop link the `nexus-wake` crate and listen through their existing microphone owner; a detection starts
   the Manager voice call in that client (updated 2026-12-19; it used to start dictation) and Core can play a
   spoken acknowledgement from `[wake] acknowledgements` (`POST /api/wake/acknowledge`).

No Swift, no NSH change, no separate app.

## Fixed decisions (user, 2026-12-15)

- **Training base:** livekit/livekit-wakeword v2.1.4 (Apache-2.0), pretrained `livekit-wakeword-encoder-standard`
  (cached under `~/.cache/livekit-wakeword/encoders`, `LIVEKIT_WAKEWORD_ENCODERS`), MPS training,
  livekit-wakeword-bench eval. LiveKit Cloud TTS is **replaced** by local TTS: Piper (via piper-sample-generator)
  plus Kokoro-82M. Trainer used as a library or pinned vendored fork with a local-TTS backend; minimal, recorded
  changes. No LiveKit Cloud account or credentials anywhere.
- **Offline:** after one `training/bootstrap` download (encoders, ~4 GB noise/room sources, TTS voices), setup,
  training, export and eval run with networking disabled, and this is proven.
- **Real data:** `training/data/real/{nexus,hey_nexus}/` (target ~100 recordings each) and `training/data/ambient/`
  (the user's working audio); a small recording CLI. Real positives are mixed into training; ambient is held out for
  false-alarm measurement.
- **Hard negatives (both models):** "next us", "nexis", "lexus", "texas", "nexxus", "connexus", "annex us",
  "hey next", plus the partner phrase where relevant.
- **Two models**, run on one feature stream; detections within 1.5 s merge into one event.
- **Core ML, not ONNX:** export from PyTorch (torch.export or jit.trace) to `mlprogram`, FP16, fixed input shapes.
  The mel front end stays outside the model, in Rust, numerically matching the training front end.
- **Neural Engine:** load with `MLComputeUnits::CPUAndNeuralEngine`; read each op's preferred device with
  `MLComputePlan`; change the graph (and retrain if needed) when heavy ops are not on the ANE. No silent CPU fallback.
- **Detection action:** the app calls a new Core endpoint `POST /api/wake {phrase, score, at}`; Core validates it and
  emits `wake.detected`. Nothing else happens on wake. The app pauses while Nexus is speaking (Core TTS playback
  state; add the smallest status signal if none exists, and record it) and stops on sleep, resuming on wake.
  *Superseded 2026-12-16 by the client decisions below; the pause during Nexus speech and the Core event remain.*

## Client integration decisions (user, 2026-12-16)

- **Where:** inside the TUI and Rune desktop (native macOS). Each links the `nexus-wake` Rust crate (Core ML) and
  feeds it from the client's one microphone owner (TUI `cpal` in `dictation.rs` / `audio_capture.rs`; Rune
  `rune-media`), so wake listening, dictation, the Manager's live call and the recorder never open the device twice.
  The microphone permission is the client's (the terminal app for the TUI). Rune in the browser, NSH, phone and iOS
  do not get it (no Core ML in the browser; mobile scope unchanged). No menu-bar app.
- **Action:** a detection starts the Manager voice call in that client (user decision 2026-12-19; it previously
  started dictation, which is no longer the wake action). Core plays the optional local spoken acknowledgement
  (`POST /api/wake/acknowledge`, phrases in `[wake] acknowledgements`, default `["Yes?", "Mm-hm?", "I'm here.",
  "Go ahead."]`, empty disables it). The client also reports the detection to Core (`wake.detected`). Listening
  pauses while the client dictates or records and while Nexus is speaking.
- **One listener:** Core coordinates a single active listener across clients, like the recorder's single capture:
  the most recently focused eligible client holds it; others show that listening is active elsewhere.
- **Default off:** enabled in Settings → Voice and speech, with per-phrase toggles (Nexus, Hey Nexus) and a
  sensitivity setting; a header indicator shows while listening. Settings and UI land in both clients (UI parity,
  `interface/` manifest).
- **Dependency:** the clients depend on `nexus-wake` by Cargo git `rev`, so `nexus-wake` needs a pushed remote before
  the client work lands. Done 2026-12-16: public `https://github.com/nottherealsanta/nexus-wake` (user decision),
  `4919757`, with a `NOTICE` listing model provenance and the CC BY training-data attributions. This goes beyond the
  phase 1 "personal/internal use only" decision: the models are now redistributed (non-commercially).
- **Privacy:** audio only in a bounded in-memory ring buffer (a few seconds); nothing written to disk or sent except
  the detection event; logs carry scores and timings only.

## Scope

In: the new component, wake listening in the TUI and Rune desktop (settings, indicator, Manager call on wake,
spoken acknowledgement), the Core
listener lease, `wake.detected` in Core, a TTS-playing status signal if missing, the `interface/` manifest entries,
docs (`docs/voice.md` wake-word section, porting-ledger row if applicable). Out: NSH, Rune in the browser, phone,
iOS, a menu-bar app, any action on wake beyond starting the Manager call and its local acknowledgement, Linux, other
languages. Anything else is reported
to the user.

## Phases and gates

- [ ] **1. Licence and feasibility.** Licence/NOTICE of the LiveKit encoder weights and every TTS voice (each voice
  and its licence; non-commercial voices excluded or flagged for the user); trained model reachable as PyTorch;
  converts to Core ML; encoder architecture. *Gate:* written finding with URLs. Stop and ask the user if a licence is
  non-permissive or conversion is infeasible.
- [ ] **2. Offline training.** Bootstrap, local TTS data, train both models on MPS, LiveKit eval. *Gate:* both trained
  with the network off (enforcement shown); recall at 0.5 and 1 false alarms/hour on the held-out test set; training
  time.
- [ ] **3. Core ML export and parity.** Export both; compare Core ML vs PyTorch on 200 clips. *Gate:* max score
  difference ≤ 0.02; `MLComputePlan` table per model (every op and its device); compute-heavy ops on the ANE or a
  justified exception.
- [ ] **4. Rust crate.** Mel front end (tested against Python on fixed clips, tolerance stated), streaming window at
  the trainer's step (~80 ms), Core ML inference, smoothing, threshold, merging. *Gate:* `cargo test`,
  `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`; `nexus-wake detect file.wav` reproduces the
  Python detections on the eval clips.
- [ ] **5. Power and performance.** CPU-only vs CPU+ANE in the real-time loop: latency per step, CPU %, energy
  (`powermetrics` ANE/CPU power, Instruments Core ML template). *Gate:* table with real numbers; ANE confirmed active.
- [ ] **6. Client integration** (replaces the menu-bar app). `nexus-wake` remote and streaming API for client
  audio; Core listener lease and `wake.detected`; TUI and Rune desktop: settings, header indicator, listener on the
  shared microphone owner, Manager call on wake, pause during dictation/recording/Nexus speech. *Gate:* in both clients,
  a live detection from the real microphone starts the Manager call and reaches Core (event log); the lease moves between
  two clients; no wake while Nexus speaks; parity screenshots; measured CPU of the listening client.
- [ ] **7. Real-world evaluation.** With the user's recordings and ambient audio: false alarms/hour and miss rate per
  phrase at the chosen threshold, with and without real data in training. *Gate:* numbers recorded; thresholds in the
  app defaults.
- [ ] **8. Land.** Push `nexus-wake`, add submodule + pin, Core lease/event, both client pins, docs, ledger row if
  applicable. Merge everything.

## Evidence

### Phase 2

2a (build child, `~/repos/nexus-wake` `062b25e`, `f4aa74a`; no remote yet): `training/` uv project pinning
`livekit-wakeword[train]==2.1.4`, `livekit-wakeword-bench==0.1.2`, `libra-tts` at git `700cd130` (v0.1.2, not on
PyPI). Libra replaces the bench `Synthesizer` at one point (`nexus_wake_train/patches.py::apply()`), keeping its
cache contract; `_check_tts_access` is replaced by a local weights check. Lexicon overlay in
`~/.cache/nexus-wake/libra-tts-model` (`NEXUS = N EH1 K S AH0 S` and the negatives); `~/model-weights` untouched.
Hard negatives via `WakeWordConfig.hard_negatives`; NC eval sources excluded through the bench `sources` setting.
`training/bootstrap`: first run 2299 s; caches: encoders 39 MiB, bench sources 2.8 GiB, pools 879 MiB, speech
subset 2.3 GiB (15 of 168 shards, ~42 h audio, to keep near the 4 GB budget). `training/offline` runs commands under
`sandbox-exec` with `(deny network*)` except loopback/unix sockets plus HF/uv offline variables:
`curl https://example.com` → `curl: (7) Failed to connect`; `socket.create_connection(('1.1.1.1',443))` →
`PermissionError: [Errno 1] Operation not permitted`. Offline smoke: Libra MLX RTF 0.238, ~185 clips/min; a 2-step
MPS training wrote a 161-tensor `state_dict`. Recorder CLI `nexus-wake-record` (dry run tested).

2b decision: test-set honesty with 8 voices — train on nina, sofia, maya, omar, jon, bob; the held-out test set uses
only aliya and sam. Counts 2000 positive / 2000 confusable / 500 sentence per phrase.

2b result (`2a321d5`, `f1b20bf`; `training/results/results.md`). Commands, each under `training/offline` and each log
opening with the two failing probes (`curl: (7) Failed to connect`, `PermissionError: [Errno 1] Operation not
permitted`): `nexus-wake setup --phrase <p> --eval`, `nexus-wake train --phrase <p>` (MPS, 5000 steps,
`ft_top_blocks=2`), `nexus-wake eval --phrase all`, `nexus-wake eval-negatives --phrase all --real-speech-minutes 600`.
Checkpoints: `~/.cache/nexus-wake/models/<phrase>/{final,calibrated}.pt` (+ ONNX for the bench only); front-end
constants for both `mel_floor=1e-9, mel_offset=9.0, mel_scale=6.0`.

Held-out voices (aliya, sam), negatives from eval-only sources (AMI, Earnings-22, People's Speech, DEMAND, MUSAN
music, slr28 RIR; 11.78 h, 2037 clips):

| Phrase | Thr @0.5 FA/h | Recall | Thr @1 FA/h | Recall | False alarms (0.5 / 1) |
| --- | --- | --- | --- | --- | --- |
| nexus | 0.65 | 0.882 | 0.62 | 0.900 | 5 / 10 |
| hey_nexus | 0.71 | 0.910 | 0.62 | 0.938 | 3 / 10 |

(The bench's default 1 h negative set gave nexus 0.922/0.934 and hey_nexus 0.918/0.926 at 0 observed false alarms;
too small to support the rate, hence the 11.8 h run.) Hard negatives at the 1 FA/h threshold (1 h set): `nexus`
accepts "nexxus" 93%, "nexis" 92%, "next us" 83%, "connexus" 28%, "lexus" 22%, "annex us" 13%, "texas" 2%, "hey next"
0%, and 18% of `hey_nexus` positives; `hey_nexus` accepts "hey next" 25%, "connexus" 14%, "nexis" 8%, the rest 0%
(including "nexus" alone). "nexxus"/"nexis" are near-homophones of "nexus"; "next us" is a real weakness for phase 7.

Timings: generation 2 h 11 min wall (both phrases concurrent; Libra MLX GPU-bound); training 46.2 min per model on
MPS (≈0.55 s/step); eval 79 s.

**Gate 2 passed (2026-12-15).**

### Phase 3

Build child, `281645d` (41 files; `training/results/coreml.md`, `computeplan_<phrase>.md`, `coreml_parity.json`).
Under `training/offline`: `nexus-wake export --phrase all`, `parity --phrase all --n 200`, `computeplan --phrase all`,
`fixtures`. Exported from `calibrated.pt` (calibration folded into `head.out`:
`score = sigmoid((logit - c) / 2)`, c = 1.12 nexus, 1.14 hey_nexus), with the explicit-attention substitution
(matches the original detector to 1.6e-5/2.8e-5). `models/<phrase>.mlpackage` 3.3 MB each, `mel [1,1160,40] →
score [1]`, FP16, macOS15; `models/manifest.json` carries the front-end constants, window/step and thresholds.
coremltools 9.0 needed a local cast shim for NumPy 2.5 (`export_coreml.py`).

Parity, 200 windows per model (100 positive peak/onset, 50 hard-negative peak, 50 other-negative peak):

| Model | Units | Max abs diff | Mean | P95 |
| --- | --- | --- | --- | --- |
| nexus | CPU_AND_NE | **0.0182** | 3.2e-3 | 9.4e-3 |
| nexus | CPU_ONLY | 0.0089 | 7.2e-4 | 2.3e-3 |
| hey_nexus | CPU_AND_NE | **0.0162** | 2.9e-3 | 8.4e-3 |
| hey_nexus | CPU_ONLY | 0.0065 | 7.0e-4 | 2.8e-3 |

`MLComputePlan` (CPU_AND_NE), both models: 314 runtime ops, **all preferred on NE** (supported CPU, NE); 91 heavy ops
(37 linear, 12 conv, 29 layer_norm, 8 matmul, 4 softmax, 1 SDPA in the head) with 0 off the NE. Per-op tables in
`training/results/computeplan_<phrase>.md`. Fixtures for phase 4: 5 synthetic clips with log-mel `.npy` and
per-step PyTorch/Core ML scores (778 KiB, `fixtures/`).

**Gate 3 passed (2026-12-15).** The ANE diff is within the gate but close (0.018); phase 4 compares detections.

### Phase 4

Build child, `2b2b087` (29 files: workspace, `crates/nexus-wake` lib + `nexus-wake` bin, Python `detect-ref`,
`training/scripts/compare_detect.py`) and `59f6017` (front-end drift measurement). `objc2 0.6`, `objc2-core-ml 0.3`
(sync compile/data-pointer APIs deprecated in 0.3.2, scoped `#[allow(deprecated)]`), `realfft`. Models compile at
runtime into a SHA-256-keyed cache and load with `CPUAndNeuralEngine` (selectable CPU-only/all).

- `cargo fmt --check` OK; `cargo clippy --all-targets -- -D warnings` clean; `cargo test`: 11 tests pass (Core ML vs
  fixtures, 5 mel, 5 merge/refractory).
- Mel: filterbank identical to librosa (max diff 0); log-mel vs fresh livekit `LogMel` **3.2e-5** (tolerance 1e-4);
  odd chunk sizes bit-identical to one-shot. The checkpoints' front-end buffers drifted from the fresh ones during
  training (EMA over buffers): `basis` 5.1e-5, `fb` 6.1e-7, identical between the two models, up to 5.4e-3 on
  log-mel. Measured impact on PyTorch scores over 46,916 steps: max 0.0026, no detection change, so Rust keeps the
  shared fresh front end and `detect-ref` uses the same (`training/scripts/measure_frontend_drift.py`).
- Core ML (ANE) per-step scores vs fixture PyTorch: max 0.016.
- Rule: no smoothing, score ≥ threshold, one 1.5 s refractory shared by both models after an emitted event, higher
  crossing score wins (LiveKit's own `WakeWordListener` also has no smoothing but a 2 s per-model debounce).
- Gate comparison, `nexus-wake detect` vs `detect-ref` on held-out clips (`training/results/rust_detect.md`):

| Clip set | Clips | Steps | Detections Rust / Python / agreed | Disagreements | Max / mean score diff |
| --- | --- | --- | --- | --- | --- |
| nexus | 200 | 11627 | 73 / 73 / 73 | 0 | 0.051 / 0.0018 |
| hey_nexus | 200 | 11831 | 91 / 92 / 91 | 1 | 0.030 / 0.0017 |

  The disagreement is at the threshold (Rust 0.6489, Python 0.6514, threshold 0.65). The 0.05 step is ANE FP16
  error, not the crate: Rust 0.4963 = coremltools Core ML 0.4958 vs PyTorch 0.4458.

**Gate 4 passed (2026-12-15).**

### Phase 5

Build child, `da28985` (`nexus-wake bench`, `scripts/bench-power.sh`, `training/scripts/parse_powermetrics.py`,
`training/results/perf.md`). Paced real-time loop (1280-sample chunks every 80 ms, both models, fixture audio,
30 s, release build, `./target/release/nexus-wake bench --duration 30 --compute-units cpu|ane --json`):

| Mode | Steps | Missed | Process CPU | Peak RSS | Front end p50 | nexus p50 | hey_nexus p50 | Step p50 / p95 / p99 / max |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| CPU only | 376 | 0 | 15.0% | 29.1 MB | 0.21 ms | 6.53 ms | 4.90 ms | 11.6 / 12.2 / 12.4 / 12.5 ms |
| CPU + NE | 376 | 0 | 1.4% | 21.9 MB | 0.21 ms | 1.01 ms | 0.74 ms | 2.0 / 2.1 / 2.6 / 2.6 ms |

Flat out (10 s): CPU 639 steps/s at 105% CPU; CPU + NE 1342 steps/s at 25% CPU.

Instruments Core ML template (`xcrun xctrace record --template 'Core ML' --launch -- … bench --duration 8`, table
`ane-hw-intervals`): CPU-only trace 0 ANE intervals; CPU + NE trace 214 intervals on channel "Apple Neural Engine"
(212 `…_main__Op0_AneInference Prediction`, 106 per model; hardware time p50 0.25 ms nexus, 0.22 ms hey_nexus).
The Power Profiler template is unavailable on macOS ("not supported on macOS. Record on iOS or iPadOS instead").
Energy (`powermetrics` needs root, so the user ran `scripts/bench-power.sh`; `training/results/power.md`, `49e0bef`).
The first run's idle baseline before CPU-only was busy (CPU median 233 mW, peaks 3.5 W), giving a negative delta;
the script now (`a445dec`) pauses 15 s before each phase, records an idle phase before and after each 120 s bench,
and reports medians (spikes from other processes reach several watts and dominate means). Second run, median mW at
1 s samples:

| Mode | Idle CPU (before / after) | Bench CPU | Bench ANE | Bench GPU | Increase over idle (CPU + ANE + GPU) |
| --- | --- | --- | --- | --- | --- |
| CPU only | 44 / 33 | 74 | 0 | 21 | **+33** (+36 CPU, −3 GPU) |
| CPU + NE | 36 / *1419* | 51 | 18 | 20 | **+33** (+15 CPU, +18 ANE, 0 GPU) |

The CPU + NE idle-after phase was busy for its whole 30 s (steady ~1.4 W, not the bench); that row uses the clean
idle-before baseline. The first run agrees (CPU + NE +31 mW). Finding: at this load both modes cost about 30–35 mW
over idle, a difference within powermetrics' resolution; the Neural Engine's clear win is CPU time (1.4% vs 15.0%)
and step latency (2.0 vs 11.6 ms), which leaves the CPU free and keeps the loop far from its 80 ms deadline. The app
keeps `CPUAndNeuralEngine`.

**Gate 5 passed (2026-12-16).**

### Phase 6

Landed (each reviewed, then pushed to its origin/main): `nexus-wake` `b3eb543` (`Detector::embedded` with models
compiled in and extracted to a content-keyed cache; `Sensitivity` Low = 0.5 FA/h thresholds, Normal = 1 FA/h (0.62),
High = Normal − 0.05; CLI deps behind a `cli` feature); interface `bf29a4e` (Voice and speech rows `dictation.wake`,
`dictation.wake_nexus`, `dictation.wake_hey_nexus`, `dictation.wake_sensitivity`; strings `wake.header.listening`,
`wake.header.elsewhere`; scenario `wake-settings.json`); Core `9faf264` merged as `d9c365d6` (in-memory
`nexus/wake.py`: listener lease, latest acquire wins, 20 s lease / 5 s heartbeat / 20 s detach grace;
`POST /api/wake` → `wake.detected`; `POST|GET /api/voice/playback` → `voice.playback`; 53 wake/voice/recorder
tests pass); Rune `77d6bd6` (one exclusive microphone owner: Dictation, Recorder, ManagerLive exclusive; Wake lowest,
preempted within 500 ms; free-watch to resume), Rune `55a152f` + `416ec61` (wake listener; turning the setting on
counts as focus), TUI `2faa104` (same owner semantics in `audio_capture.rs`, `wake.rs`, focus reporting). Tests: TUI
lib 633 + behaviour 134 pass; Rune lib 495 pass, headless_smoke 271 pass with the 5 baseline failures also failing on
origin/main. Real Core ML smoke test in each client detects the fixture (TUI: 3.0 s cold, 0.4 s warm load).

Live test (user, 2026-12-16, real microphone): the TUI and Rune both start dictation on the wake word. The Rune app
bundle from `scripts/nexus` lacked `NSMicrophoneUsageDescription`; added. Off switches in Rune's light theme are a
faint white pill (pre-existing, all switches).

Still to record for the gate: lease moving between two clients, no wake while Nexus speaks, parity screenshots,
clippy/fmt/manifest checks, idle-listening CPU of each client.

### Wake acknowledgement (2026-12-19, branch `wake-ack`)

Core: new config key `wake.acknowledgements` (array of strings, default `["Yes?", "Mm-hm?", "I'm here.",
"Go ahead."]`; trimmed, empties dropped, capped at 10 phrases of 40 chars, empty disables) and
`POST /api/wake/acknowledge` (body `{}` or optional holder `token`; random phrase with no immediate repeat;
streamed `audio/wav` like `/api/voice/speak` with `X-Nexus-Ack-Text`; `204` when empty or TTS unavailable;
never enters Manager/model context or the timeline). Warm TTS: `SpeechService.warm()` starts the worker and loads
the model with a discarded tiny synth; a wake listener lease holds the worker/model warm (cancels the 10-minute
idle unload) and the last release/expiry resumes the idle timer. Interface: row `dictation.wake_acknowledgements`
("Wake reply phrases", core/both, comma-separated text); the `dictation.wake` note now says it starts the Manager
voice call (`8873894` on branch `wake-ack`). Client wiring for the row and the acknowledgement playback is still
pending in Rune and TUI.

### Phase 1

Licence finding (scout, 2026-12-15; URLs are the evidence):

| Item | Licence | Source | Use |
| --- | --- | --- | --- |
| livekit-wakeword v2.1.4 code | Apache-2.0 | [LICENSE](https://github.com/livekit/livekit-wakeword/blob/v2.1.4/LICENSE) | trainer |
| Encoder weights (`encoders.tar.gz`, GitHub v2.0.0 release, SHA-256 checked) | Apache-2.0 per NOTICE: "the model weights (*.onnx, *.tflite, encoders.tar.gz) are licensed under the Apache License, Version 2.0" | [NOTICE](https://github.com/livekit/livekit-wakeword/blob/v2.1.4/NOTICE), [release](https://github.com/livekit/livekit-wakeword/releases/tag/v2.0.0) | base model; **pretraining data undisclosed** ("trained in part on synthetic speech") |
| livekit-wakeword-bench v0.1.2 | Apache-2.0 | [LICENSE](https://github.com/livekit/wakeword-bench/blob/v0.1.2/LICENSE) | eval |
| Bench eval data | DEMAND CC BY 4.0; **WHAM! CC BY-NC 4.0; ESC-50 CC BY-NC; Treble10 RIR CC BY-NC-SA 4.0**; MUSAN music mixed BY/BY-SA/PD; OpenSLR 28 RIR Apache-2.0; AMI CC BY 4.0; Earnings-22 CC BY-SA 4.0; People's Speech CC BY | [sources.py](https://github.com/livekit/wakeword-bench/blob/v0.1.2/src/livekit_wakeword_bench/sources.py#L319-L434) | held-out eval only |
| Training noise/RIR/speech | MUSAN CC BY 4.0; DNS-Noise (AudioSet subset) CC BY 4.0; **MIT environmental RIRs: licence unknown**; LibriSpeech CC BY 4.0; FLEURS CC BY 4.0; Common Voice 17 CC0 | [data.py](https://github.com/livekit/livekit-wakeword/blob/v2.1.4/client/python/src/livekit/wakeword_train/data.py#L26-L41), [MIT RIR card](https://huggingface.co/datasets/davidscripka/MIT_environmental_impulse_responses) | training |
| piper-sample-generator | MIT; LibriTTS-R multi-speaker checkpoint (904 speakers), dataset CC BY 4.0; Piper grants no licence over voices | [repo](https://github.com/rhasspy/piper-sample-generator), [card](https://huggingface.co/datasets/rhasspy/piper-checkpoints/blob/main/en/en_US/libritts_r/medium/MODEL_CARD), [policy](https://github.com/OHF-Voice/piper1-gpl/blob/main/docs/LICENSING.md) | TTS |
| Piper voices | `en_US-ljspeech-medium` public domain; `en_GB-cori-medium` CC BY 4.0 (Hi-Fi TTS); **`en_US-lessac-medium` research-only; `en_GB-alan-medium` all rights reserved; `en_US-amy-medium` unstated** | [piper-voices](https://huggingface.co/rhasspy/piper-voices) MODEL_CARDs | TTS |
| Kokoro-82M weights, `kokoro`, `misaki` | Apache-2.0; 28 English voices (20 `a*`, 8 `b*`) | [card](https://huggingface.co/hexgrad/Kokoro-82M), [VOICES.md](https://huggingface.co/hexgrad/Kokoro-82M/blob/main/VOICES.md) | TTS |
| Piper engine, espeak-ng | GPL-3.0 | [piper1-gpl](https://github.com/OHF-Voice/piper1-gpl), [espeak-ng](https://github.com/espeak-ng/espeak-ng/blob/master/COPYING) | training-time tools only, never shipped |

Architecture: PyTorch `nn.Module` (`load_pretrained()` loads `model.safetensors`). Front end: 16 kHz, causal STFT
as `conv1d`, n_fft 512, 400-sample right-aligned Hann, hop 160, 40 mels 40–7600 Hz (librosa filterbank),
`(log(mel + 1e-6) + 6) / 4` ([nn.py#L16-L85](https://github.com/livekit/livekit-wakeword/blob/v2.1.4/client/python/src/livekit/wakeword_train/nn.py#L16-L85)).
Encoder: 3 stride-2 causal conv2d → 4 causal Conformer blocks (144-dim, 4 heads, kernel 15) → 96-dim embedding,
80 ms per frame; head scores the last 16 encoder frames (convs, LayerNorm, MHA, linear)
([nn.py#L186-L290](https://github.com/livekit/livekit-wakeword/blob/v2.1.4/client/python/src/livekit/wakeword_train/nn.py#L186-L290)).
The trainer fine-tunes the head plus the top 2 encoder blocks (`ft_top_blocks=2`), saves `state_dict` checkpoints,
and exports a stateful streaming ONNX through `StreamingConformerDetector` (fixed 80 ms chunk + state). TTS is
contained in bench `tts.py` `Synthesizer` (LiveKit Inference); the local backend replaces it there.

User decisions on the finding (2026-12-15):

1. **Personal/internal use only**; nothing is redistributed commercially.
2. **TTS: Libra-TTS only** (`~/model-weights/Libra-TTS`, run by the `libra-tts` 0.1.2 package, Apache-2.0;
   [model card](https://huggingface.co/Ekam/Libra-TTS): Ekam's Libra TTS, distilled from Qwen3-TTS-12Hz-1.7B,
   Apache-2.0). This **replaces Piper and Kokoro** from the original brief. The local folder has no licence or
   hashes of its own, so its identity with the public release is unconfirmed. Libra has 8 fixed voices (nina, sofia,
   aliya, maya, omar, jon, bob, sam), 12 styles, 2 paces, temperature and seed; no cloning. Risk: low speaker
   diversity. Mitigation inside the decision: every voice × style × pace × seed/temperature, speed and pitch
   perturbation as augmentation, and the user's real recordings. Pronunciation hints go through its ARPAbet lexicon
   (`frontend/en_lexicon.tsv` has no entry for nexus or any hard negative). The PyTorch path is CPU-only (about 10×
   slower than real time); generation uses the MLX backend.
3. **Keep the MIT environmental RIRs** (licence unstated; acceptable for personal use).
4. **Drop the non-commercial sources from eval** (WHAM!, ESC-50, Treble10); the bench set is used without them.

Conversion spike (build child, `/tmp/wake-spike`, 2026-12-15; torch 2.15.0, coremltools 9.0, Python 3.12.16):

- `encoders.tar.gz` SHA-256 `a13a83c3…4922e7` matches `ENCODERS_RELEASE`; contains `encoders/{standard,micro}/`
  (`model.safetensors`, `config.json`), `NOTICE` (Apache-2.0 text quoted above) and the Apache-2.0 `LICENSE`.
- Receptive field: head uses the last 16 encoder frames; 4 blocks × causal attention `left=32` → 145 encoder frames
  = **1160 log-mel frames (11.6 s)**. Baked front-end constants differ from the module defaults:
  `mel_floor=1e-9, mel_offset=9.0, mel_scale=6.0`, so the exporter must write them into the model metadata.
- **Chosen: stateless window** `mel [1,1160,40] → score [1]`, `mlprogram`, FP16, macOS15. Masked
  `scaled_dot_product_attention` gives wrong results on the ANE (PyTorch 0.236 vs ANE 0.794; max diff 0.56 over 50
  windows) although it is placed there; replaced by explicit `matmul → softmax(+additive mask) → matmul` in the four
  Conformer blocks. After that, `MLComputePlan` puts **all 314 runtime ops on the NE** (58 heavy ops, 0 off the NE).
  Parity against PyTorch fp32 over 50 windows: ANE max 1.64e-2 (mean 1.8e-3), CPU 2.1e-3, GPU 1.8e-3. Median
  predict 0.40 ms (CPU+NE) vs 0.75 ms (CPU only).
- Streaming variant (mel chunk + 8 state tensors) converts after an int64→int32 `step` change but every op is planned
  on the CPU, so it is rejected.

**Gate 1 passed (2026-12-15):** no licence blocks personal use; conversion is feasible with the ANE. Carry-over
risk: the ANE parity margin (1.6e-2 against the 0.02 gate) is tight; phase 3 measures it on 200 trained-model clips.

## Open risks

(filled in as phases land)
