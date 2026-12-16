---
license: apache-2.0
language:
- en
tags:
- audio
- barge-in
- voice-agents
- interruption-detection
- backchannel-classification
- conversational-ai
---
# Trelis Barge-In Detector

Detect user interruptions during AI voice-agent playback and distinguish them from backchannels that let the agent continue speaking.

Includes Silero VAD, playback arming, the one-second early-reply reflex, the learned classifier and the aggressive FT8 voice isolator with its native runtime. The recommended example enables FT8 before interruption detection. The classifier loader separately downloads the pinned [Moonshine Tiny](https://huggingface.co/UsefulSensors/moonshine-tiny) base (MIT). [Third-party notices](THIRD_PARTY_NOTICES.md).

## Licence

Available under the [Apache License 2.0](LICENSE).

## Install and run

Accept access on this page, then use Python 3.12 and [uv](https://docs.astral.sh/uv/). This CPU setup is tested on Linux:

```bash
uvx --from huggingface-hub==0.36.2 hf auth login
uvx --from huggingface-hub==0.36.2 hf download \
  Trelis/barge-in-detector --local-dir trelis-barge
cd trelis-barge
uv venv --python 3.12
uv pip install --index-url https://download.pytorch.org/whl/cpu \
  torch==2.11.0 torchaudio==2.11.0
uv pip install -r requirements.txt
uv run --no-project python example.py microphone.wav \
  --playback 0 3 --voice-isolator voice-isolation
```

Supply a 16 kHz mono microphone WAV and the actual audible assistant-playback intervals in seconds; repeat `--playback START STOP` for additional replies. The example prints JSON events with recording timestamps and continues replaying each interval to show episode endings. It does not control audio playback. To run the included contract tests: `uv run --no-project python -m unittest -v test_barge_detector`.

## Packaged FT8 voice isolation

The repository includes the aggressive **FT8 epoch-20 voice isolator**, native runtime and streaming adapter in [`voice-isolation/`](voice-isolation/README.md). It suppresses background speech and noise before both the VAD guard and interruption classifier. The recommended command enables this packaged model without downloading a second Trelis repository:

```bash
uv run --no-project python example.py microphone.wav --playback 0 3 --voice-isolator voice-isolation
```

The loader verifies both the model and native-library hashes before loading native code. The native runtime requires x86-64 Linux with glibc. The model SHA-256 is `d4b2cdb7e9425120dc59ce50fb5413dda0f327e36895e44da9cd54500f2b6a71`; see the [package manifest](voice-isolation/manifest.json) for all file hashes. For reproducible installations, download this repository at a full commit hash.

For streaming use:

```python
from barge_detector import BargeDetector
from voice_isolation import load_voice_isolator

model = load_voice_isolator("voice-isolation")
stream = model.stream()
try:
    detector = BargeDetector(enhancer=stream)
    # Use playback_started(), feed(pcm16) and playback_stopped() as below.
    # Supply raw microphone PCM to feed(); do not enhance it twice.
finally:
    stream.close()
```

Keep the model alive and one independent enhancement stream per detector for its lifetime. Playback transitions reset enhancement state. Incomplete frames are buffered during playback and discarded when it stops. Event times do not compensate for native-model delay. FT8 is intended here for interruption detection; it can remove quiet caller words. Keep ASR on a separate raw or independently evaluated less-aggressive stream. [Trelis Voice Isolator](https://huggingface.co/Trelis/voice-isolator) is the separately versioned repository for that listening use; moving its release does not change the FT8 bytes packaged here.

Enhancement runs throughout each armed playback interval. Loading or processing errors are raised to the caller. The Python constructor without an `enhancer` and the CLI without `--voice-isolator` retain raw-audio behavior. Run the included tests with `uv run --no-project python -m unittest -v test_barge_detector test_voice_isolation`.

## Raw-audio integration

```python
from barge_detector import BargeDetector

# One per microphone stream; load once before playback.
detector = BargeDetector()

# Arm at the first audible sample of each committed reply.
detector.playback_started()

def on_microphone_pcm(pcm16):
    # PCM16 little-endian, mono, 16 kHz; whole-sample chunks.
    for event in detector.feed(pcm16):
        if event.kind == "barge":
            # Your app stops output and discards queued audio.
            stop_assistant_playback()
            detector.playback_stopped()
            break

# Also disarm when playback finishes or is cancelled.
# detector.playback_stopped()
```

Serialize calls on a worker thread, away from your realtime audio callback or async event loop. Arm only while committed assistant audio is audible, not while TTS is generating or a speculative reply is pending. `playback_stopped()` disarms and clears audio/VAD state; `playback_started(new_reply=False)` starts a fresh context without reopening the early-reply reflex for an already-started reply.

The guard requires five consecutive 32 ms Silero frames at probability ≥ 0.8. During the first 1,000 ms of a new reply, a confirmation triggers `barge` with reason `early_vad`, bypassing the classifier. Later confirmations score up to two seconds of microphone context; scores ≥ 0.5 trigger reason `classifier`. There is no duration-only fallback. Set `reflex_window_ms=0` to disable the reflex.

Events are `speech_onset`, `barge` and `speech_over`, timed in milliseconds since `playback_started()`. A barge fires once per speech episode; if you continue feeding while armed, 550 ms below the smoothed VAD offset threshold closes the episode. `score` is the classifier's interruption score only for `reason="classifier"`; reflex events have score 0.

## Benchmark

Historical [TurnBench](https://github.com/SesameAILabs/turnbench) replay, 26 October 2026: all 38 development conversations, 347 interruptions and 3,733 negative spans.

| Measured pipeline | Interruptions caught | Negative spans charged | Recall | Negative-span FPR |
|---|---:|---:|---:|---:|
| Dialt classifier, raw audio | 320 / 347 | 402 / 3,733 | 92.22% | 10.77% |
| FT8 + Dialt classifier | 308 / 347 | 282 / 3,733 | 88.76% | 7.55% |
| Strict Silero VAD | 341 / 347 | 1,278 / 3,733 | 98.27% | 34.24% |
| VAP OTO (threshold 0.5) | 329 / 347 | 1,357 / 3,733 | 94.81% | 36.35% |

FT8 reduced charged negative spans by 29.9% while losing 12 interruption detections. Both classifier arms retained the one-second early-reply reflex. These were fixed pipelines at different operating points: Dialt used audio-derived playback arming and VAP ran continuously. Negative-span FPR is not false alarms per hour. This development set is not an independent held-out test or a live-latency measurement.

These results come from the historical Dialt pipeline, rather than a new benchmark run of this standalone wrapper. The historical classifier serialization differs from the public file; the FT8 bundle and native-runtime hashes match this package. The standalone example runs enhancement throughout each playback interval and does not reproduce the broker's sleep gate. Do not treat package verification as new quality qualification. [Machine-readable counts, source pins and limitations](benchmarks/turnbench-2026-10-26.json).

## Limitations

The detector can confuse background speech with an intended interruption and can miss quiet or short interruptions. The early-reply reflex bypasses the learned classifier.
