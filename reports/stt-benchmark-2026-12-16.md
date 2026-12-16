# Local speech-to-text benchmark (2026-12-16)

Compares three local STT models on Apple Silicon for dictation and the Manager's voice:

- **Cohere Transcribe 2 Nano** (`mlx-community/cohere-transcribe-2.0-nano-8bit`, MLX 8-bit via `mlx-audio` from GitHub): the candidate.
- **Parakeet Redux** (`moondream/parakeet-redux`, Moondream Photon): Nexus dictation's current model (`[voice] stt_model`).
- **LFM3-Audio 2B** (`LiquidAI/LFM3-Audio-2B-MLX-4bit`): the Manager's local voice model (`lfm-voice/`), whose second "Perform ASR in English." pass produces the request text.

**Outcome:** Cohere Transcribe 2 Nano was chosen. It has the lowest overall normalized WER (7.2% vs 11.4% for Parakeet Redux
and 7.8% for LFM3), halves Parakeet Redux's error rate in noise (11.1% vs 23.1%), and is the fastest and smallest
(0.037 s median per clip, 0.7 GB peak RSS). LFM3 is slightly better on clean Libra voices, but 4× slower and 3× larger.
Follow-up: replace Parakeet Redux in dictation and use Cohere for the Manager voice's ASR pass instead of a second LFM3 pass.

## Method

- **Machine:** Apple M6, macOS 27.2.1 (arm64).
- **Corpus:** 30 developer-dictation sentences (below). Each was spoken by 3 macOS `say` voices (Daniel, Samantha, Flo,
  16 kHz mono PCM16) and 3 Libra-TTS voices (`~/model-weights/Libra-TTS`: nina, omar, sofia; 24 kHz resampled to
  16 kHz with ffmpeg) = 180 clean clips. A noisy subset adds white Gaussian noise at 10 dB SNR to 10 sentences × 6 voices = 60 clips.
  Total 240 clips, 983.5 s of audio. No real microphone recordings were included.
- **Runners:** Parakeet Redux through Nexus's exact Photon path (`md.photon(..., model_path=<pinned snapshot>)`,
  `client.transcribe(audio=wav, timestamps="none")`) in the `nexus-core` venv, on MPS and CPU. LFM3 through
  `lfm_voice.server.VoiceModel.stream_reply` with the Manager's ASR prompt and `max_tokens=128` in the `lfm-voice` venv.
  Cohere through `mlx_audio.stt.load(...).generate(path, language="en")` in a separate Python 3.12 env.
- **Timing:** one warm-up clip per model, then per-clip decode time (excludes file loading and scoring). RTF = total decode time / audio duration. Peak RSS is `ru_maxrss` of each single-model process.
- **Scoring:** jiwer. **Norm WER** (primary) applies the Open ASR Leaderboard / Whisper `EnglishTextNormalizer`
  (`whisper-normalizer` 1.0.1) to reference and hypothesis, so "January second, twenty twenty five" equals "January 2, 2025".
  **Strict WER** only lowercases, strips punctuation and collapses whitespace. **Content errors** counts clips with Norm WER > 0.

## Results

| Model | Source | Clips | Norm WER | Strict WER | Content errors | Median latency (s) | p90 latency (s) | RTF |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| Cohere Transcribe 2 Nano (MLX 8-bit) | say | 90 | 5.47% | 14.64% | 25/90 | 0.036 | 0.067 | 0.014 |
| Cohere Transcribe 2 Nano (MLX 8-bit) | libra | 90 | 6.08% | 14.76% | 25/90 | 0.037 | 0.073 | 0.010 |
| Cohere Transcribe 2 Nano (MLX 8-bit) | noisy | 60 | 11.05% | 20.51% | 31/60 | 0.037 | 0.081 | 0.011 |
| **Cohere Transcribe 2 Nano (MLX 8-bit)** | **all** | **240** | **7.17%** | **16.28%** | **81/240** | **0.037** | **0.073** | **0.011** |
| Parakeet Redux (MPS) | say | 90 | 8.27% | 17.38% | 32/90 | 0.059 | 0.070 | 0.017 |
| Parakeet Redux (MPS) | libra | 90 | 6.08% | 11.67% | 31/90 | 0.060 | 0.085 | 0.014 |
| Parakeet Redux (MPS) | noisy | 60 | 23.13% | 27.40% | 46/60 | 0.049 | 0.071 | 0.012 |
| **Parakeet Redux (MPS)** | **all** | **240** | **11.38%** | **18.01%** | **109/240** | **0.058** | **0.073** | **0.015** |
| Parakeet Redux (CPU) | say | 90 | 8.39% | 17.50% | 32/90 | 0.107 | 0.144 | 0.030 |
| Parakeet Redux (CPU) | libra | 90 | 6.20% | 11.90% | 31/90 | 0.141 | 0.181 | 0.029 |
| Parakeet Redux (CPU) | noisy | 60 | 22.79% | 27.08% | 47/60 | 0.136 | 0.173 | 0.030 |
| **Parakeet Redux (CPU)** | **all** | **240** | **11.38%** | **18.06%** | **110/240** | **0.122** | **0.169** | **0.030** |
| LFM3-Audio 2B (MLX 4-bit) | say | 90 | 6.33% | 15.95% | 26/90 | 0.142 | 0.192 | 0.040 |
| LFM3-Audio 2B (MLX 4-bit) | libra | 90 | 3.89% | 13.93% | 21/90 | 0.147 | 0.200 | 0.032 |
| LFM3-Audio 2B (MLX 4-bit) | noisy | 60 | 15.31% | 25.80% | 32/60 | 0.167 | 0.193 | 0.035 |
| **LFM3-Audio 2B (MLX 4-bit)** | **all** | **240** | **7.80%** | **17.88%** | **79/240** | **0.146** | **0.194** | **0.035** |

### Load time and memory

| Model | Load (s) | Total decode (s) | Peak RSS (MB) | Runtime versions |
|---|---:|---:|---:|---|
| Cohere Transcribe 2 Nano (MLX 8-bit) | 0.58 | 11.28 | 688 | Python 3.12.16, MLX 0.32.5, mlx-audio (GitHub main) |
| Parakeet Redux (MPS) | 3.42 | 14.28 | 1566 | Python 3.14.10, moondream 2.6.1, torch 2.14.1 |
| Parakeet Redux (CPU) | 3.22 | 29.33 | 1301 | same |
| LFM3-Audio 2B (MLX 4-bit) | 0.51 | 34.83 | 2345 | Python 3.12.16, mlx-vlm 0.8.0 |

## Worst examples (normalized)

**Cohere Transcribe 2 Nano.** Mostly formatting the normalizer does not reconcile (`2 30 p m` vs `230 pm`, `19` vs `19th`); real misrecognitions only in noise.

| Clip | Reference | Hypothesis | WER |
|---|---|---|---:|
| libra__nina__s04 | the meeting is on tuesday march 19th at 230 pm | the meeting is on tuesday march 19 at 2 30 p m | 50% |
| say__Flo__s22__noisy | the bug was introduced in commit deadbeef on january 2nd 2025 | the book was introduced in the miss sp on january 2 2025 | 45% |
| say__Flo__s01__noisy | rename the function parse config to load settings | rename the function or comment below settings | 50% |
| say__Daniel__s04 | the meeting is on tuesday march 19th at 230 pm | the meeting is on tuesday march 19 at 2.30 p m | 40% |

**Parakeet Redux (MPS).** Breaks down in noise; also errors on clean `say` speech.

| Clip | Reference | Hypothesis | WER |
|---|---|---|---:|
| say__Flo__s27__noisy | validate the json schema against the manifest in the interface repo | now we paper jfon email attempts to manufactur and the info paper | 100% |
| say__Flo__s12__noisy | push the changes to origin main and then bump the submodule pin | put the danger to all your name and then one with that hard to opin | 92% |
| say__Flo__s22__noisy | the bug was introduced in commit deadbeef on january 2nd 2025 | the voice will introduce him from new zealand on january 2 2025 | 73% |
| say__Flo__s02 | run cargo test in the nexus core crate | run cargo test and annexes core credit | 50% |
| libra__omar__s08 | check the logs for the worker pid 4912 | check the logs for the worker p i d 491.2 | 50% |

**LFM3-Audio 2B.** Also degrades in noise; occasionally paraphrases on clean speech.

| Clip | Reference | Hypothesis | WER |
|---|---|---|---:|
| say__Flo__s27__noisy | validate the json schema against the manifest in the interface repo | valid for jsom team will attempt to manifest an info page with 0 | 109% |
| say__Flo__s22__noisy | the bug was introduced in commit deadbeef on january 2nd 2025 | the protocol is approved in the recess from january 2 2025 | 64% |
| say__Flo__s22 | the bug was introduced in commit deadbeef on january 2nd 2025 | the book was introduced and committed before january 2 2025 | 55% |
| say__Flo__s03 | bump the pin to commit a one b 2 c 3 | submitted to committee one b 2 c 3 | 45% |

## Corpus

| Id | Category | Text |
|---|---|---|
| s01 | code | Rename the function parse config to load settings. |
| s02 | command | Run cargo test in the nexus core crate. |
| s03 | code | Bump the pin to commit a1b2c3. |
| s04 | numbers | The meeting is on Tuesday, March nineteenth at two thirty PM. |
| s05 | code | Move the branch from staging to production. |
| s06 | numbers | Update the dependency to version two point six point one. |
| s07 | numbers | There are twelve open pull requests and three failing checks. |
| s08 | code | Check the logs for the worker PID four nine one two. |
| s09 | prose | I need to refactor the authentication middleware before the release. |
| s10 | code | Run the voice benchmark on MPS and compare it to the CPU run. |
| s11 | names | The model snapshot lives in the Hugging Face cache under parakeet redux. |
| s12 | code | Push the changes to origin main and then bump the submodule pin. |
| s13 | command | Please delete the temporary directory. |
| s14 | command | Stop. |
| s15 | command | Run the tests. |
| s16 | command | Open the settings file. |
| s17 | numbers | Set the timeout to thirty seconds and the retry count to five. |
| s18 | names | Send the report to Maria on Friday morning. |
| s19 | names | My name is Priya Nair and I work on the infrastructure team. |
| s20 | code | Add a URL parameter named page size with a default of fifty. |
| s21 | prose | Translate the error messages into German and Japanese. |
| s22 | numbers | The bug was introduced in commit deadbeef on January second, twenty twenty five. |
| s23 | prose | Check whether the microphone permission is granted in system settings. |
| s24 | prose | Roll back the last migration and reapply it carefully. |
| s25 | numbers | Concurrency went from forty requests per second to one hundred twenty. |
| s26 | names | Let's schedule a call with Doctor Okafor next Thursday at nine. |
| s27 | code | Validate the JSON schema against the manifest in the interface repo. |
| s28 | command | Turn off verbose logging for the websocket server. |
| s29 | prose | The quick brown fox jumps over the lazy dog. |
| s30 | prose | Summarize the differences between the two transcribers and save the output as results dot markdown. |

## Caveats

- Synthetic TTS speech is clean and well articulated, and white noise is not a real room, so absolute WER is optimistic
  for microphone dictation. The ranking, not the absolute numbers, is the result.
- The normalizer still scores spelling and formatting variants (`deadbeef` vs `dead beef`, `2 30 p m` vs `230 pm`) as errors.
- The benchmark harness was a throwaway directory (`~/stt-bench`) and has been deleted; this report is the record.
