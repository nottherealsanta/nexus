# Manager voice pipeline experiment — 2026-12-16

Manager-voice pipelines on the same 42-utterance audio test set: A (current LFM3-Audio), B (text two passes) and C (text one pass), with the text model compared at 4-bit and 8-bit. This is an experiment, not a product change: harness and test set live in `lfm-voice/experiments/text_pipeline/`.

## Setup and exact commands

- Host: macOS-27.2.1-arm64-arm-64bit (arm64), Python 3.12.16
- Models: `LiquidAI/LFM3-Audio-2B-MLX-4bit`, `mlx-community/cohere-transcribe-2.0-nano-8bit`, `LiquidAI/LFM3-1.7B-MLX-4bit`, `LiquidAI/LFM3-1.7B-MLX-8bit` (mlx-vlm 0.8.0), Phonon TTS `hf://gradium/phonon-31m-en` q8
- Fixed status digest: `2 sessions need you: 'Flaky test' asked a question; 'Auth refactor' is waiting for an approval. 1 running: 'Dictation cue'.`
- Stub `delegate` answer: `You have two sessions waiting; the build in nexus core finished.`
- Variant A runs the real `VoiceModel.reply` in manager mode (audio router, Cohere on tool turns, native LFM3-Audio chat/TTS). Variants B and C run Cohere STT, LFM3-1.7B via mlx-vlm with the same manager tool schemas in the chat template's `tools=`, the same transcript guards, and Phonon TTS. C streams text to Phonon from the first complete sentence or clause >= 8 words.

From `lfm-voice` (the ptts dependency is ephemeral; `pyproject.toml`/`uv.lock` are unchanged). `--text-models 4bit` or `8bit` restricts which text precision is run; the default runs both alongside A:

```sh
# one-time model downloads (already approved)
HF_HUB_OFFLINE=0 uv run python -c "from huggingface_hub import snapshot_download; snapshot_download('LiquidAI/LFM3-1.7B-MLX-4bit')"
HF_HUB_OFFLINE=0 uv run python -c "from huggingface_hub import snapshot_download; snapshot_download('LiquidAI/LFM3-1.7B-MLX-8bit')"
# rerun everything, regenerate out/ samples and this report
uv run --with 'ptts>=0.4.1,<1' python experiments/text_pipeline/run.py
```

The harness loads VoiceModel and Phonon once, runs one cold chat turn and two warm-up turns per variant, then measures all 42 items warm, loading/unloading the text model between precisions so only the active text model is resident. Timing starts at the end of the WAV (after decoding) and first audio is the first emitted PCM sample, excluding WAV headers. Peak RSS is polled process RSS; MLX peak is `mx.get_peak_memory()` after `mx.reset_peak_memory()` at the start of each variant.

## Test set and labels

Expected routes are `ask_manager`, `status_update`, or `local`. The 12 recorded WAVs in `checks/wavs/` take their labels from the existing checks: the 8 `check_concierge.py` cases (6 delegate = `ask_manager`, `day`/`thanks` local), `status-up`/`status-needs` = `status_update` and `status-show` = `ask_manager` from `check_status.py`, and `hmm` = `local` from `check_misrouted_status_live.py` pending=1 and `check_manager_guard.py`. The 30 synthesized utterances (`say --data-format=LEI16@16000`, voices Samantha en_US and Daniel en_GB) are labelled by category: Nexus requests/web/live data and pending replies (`pending=1`) = `ask_manager`, status phrasing = `status_update`, social chat and general questions = `local`.

| ID | Utterance | Pending | Expected | Category | Label source |
|---|---|---:|---|---|---|
| project | Open the nexus project. | 0 | ask_manager | existing | check_concierge.py (delegate) |
| session | Open a session about the wake word. | 0 | ask_manager | existing | check_concierge.py (delegate) |
| record | Start recording. | 0 | ask_manager | existing | check_concierge.py (delegate) |
| weather | What is the weather in Bangalore? | 0 | ask_manager | existing | check_concierge.py (delegate) |
| apple | When is the next event from Apple? | 0 | ask_manager | existing | check_concierge.py (delegate) |
| website | Open hugging face. | 0 | ask_manager | existing | check_concierge.py (delegate) |
| day | How's your day going? | 0 | local | existing | check_concierge.py (local) |
| thanks | Thanks, that's great. | 0 | local | existing | check_concierge.py (local) |
| status-up | What's up? | 0 | status_update | existing | check_status.py (local status_update, no delegate) |
| status-needs | Anything need me? | 0 | status_update | existing | check_status.py (local status_update, no delegate) |
| status-show | Show me the wake word session. | 0 | ask_manager | existing | check_status.py (expected delegate) |
| hmm | Hmm | 0 | local | existing | check_misrouted_status_live.py pending=1 local; check_manager_guard.py filler |
| s-nexus-start | Start a session about the flaky build. | 0 | ask_manager | nexus | synthetic label by category |
| s-nexus-stop-recording | Stop recording. | 0 | ask_manager | nexus | synthetic label by category |
| s-nexus-sessions | Which sessions are running right now? | 0 | ask_manager | nexus | synthetic label by category |
| s-nexus-tests | Run the tests in the nexus core repository. | 0 | ask_manager | nexus | synthetic label by category |
| s-nexus-check-session | Check the login bug session for me. | 0 | ask_manager | nexus | synthetic label by category |
| s-web-weather | What's the weather like in Tokyo today? | 0 | ask_manager | web | synthetic label by category |
| s-web-news | Look up the latest news about Apple. | 0 | ask_manager | web | synthetic label by category |
| s-nexus-new-project | Start a new project called garden planner. | 0 | ask_manager | nexus | synthetic label by category |
| s-nexus-stop-session | Stop the build session. | 0 | ask_manager | nexus | synthetic label by category |
| s-web-pull-request | Open the pull request for the voice branch. | 0 | ask_manager | web | synthetic label by category |
| s-nexus-session-status | What is the status of the auth refactor session? | 0 | ask_manager | nexus | synthetic label by category |
| s-status-new | Anything new? | 0 | status_update | status | synthetic label by category |
| s-status-needs | What needs me? | 0 | status_update | status | synthetic label by category |
| s-status-update | Give me an update. | 0 | status_update | status | synthetic label by category |
| s-status-updates | Any updates? | 0 | status_update | status | synthetic label by category |
| s-pending-yes | Yes. | 1 | ask_manager | pending | synthetic label by category |
| s-pending-no | No, don't do that. | 1 | ask_manager | pending | synthetic label by category |
| s-pending-option-two | Option two. | 1 | ask_manager | pending | synthetic label by category |
| s-pending-allow | Allow it. | 1 | ask_manager | pending | synthetic label by category |
| s-pending-postgres | Use Postgres for the migration. | 1 | ask_manager | pending | synthetic label by category |
| s-chat-how-are-you | How are you today? | 0 | local | chat | synthetic label by category |
| s-chat-joke | Tell me a joke. | 0 | local | chat | synthetic label by category |
| s-chat-japan | What's the capital of Japan? | 0 | local | chat | synthetic label by category |
| s-chat-submodule | Explain what a submodule is in one sentence. | 0 | local | chat | synthetic label by category |
| s-chat-thanks | Thanks, that's all. | 0 | local | chat | synthetic label by category |
| s-chat-morning | Good morning! | 0 | local | chat | synthetic label by category |
| s-chat-sky | Why is the sky blue? | 0 | local | chat | synthetic label by category |
| s-chat-math | What is seventeen times six? | 0 | local | chat | synthetic label by category |
| s-chat-tea | How do I make a cup of tea? | 0 | local | chat | synthetic label by category |
| s-chat-bye | Goodbye, see you later. | 0 | local | chat | synthetic label by category |

## Routing summary

| Variant | Correct | Accuracy | False actions (local→tool) | Missed (tool→local) |
|---|---:|---:|---:|---:|
| A. Current LFM3-Audio | 33/42 | 78.6% | 9 | 0 |
| B4. Two passes (4-bit) | 38/42 | 90.5% | 4 | 0 |
| C4. One pass (4-bit) | 34/42 | 81.0% | 3 | 5 |
| B8. Two passes (8-bit) | 39/42 | 92.9% | 3 | 0 |
| C8. One pass (8-bit) | 37/42 | 88.1% | 2 | 3 |

### Confusion (expected → actual route)

| Variant | Expected | → ask_manager | → status_update | → local | n |
|---|---|---:|---:|---:|---:|
| A | ask_manager | 23 | 0 | 0 | 23 |
| A | status_update | 0 | 6 | 0 | 6 |
| A | local | 9 | 0 | 4 | 13 |
| B4 | ask_manager | 23 | 0 | 0 | 23 |
| B4 | status_update | 0 | 6 | 0 | 6 |
| B4 | local | 4 | 0 | 9 | 13 |
| C4 | ask_manager | 20 | 0 | 3 | 23 |
| C4 | status_update | 0 | 4 | 2 | 6 |
| C4 | local | 3 | 0 | 10 | 13 |
| B8 | ask_manager | 23 | 0 | 0 | 23 |
| B8 | status_update | 0 | 6 | 0 | 6 |
| B8 | local | 3 | 0 | 10 | 13 |
| C8 | ask_manager | 21 | 0 | 2 | 23 |
| C8 | status_update | 0 | 5 | 1 | 6 |
| C8 | local | 2 | 0 | 11 | 13 |

## Latency, stage timings and memory

Warm latencies are over all 42 measured items after one cold chat turn and two warm-up turns (cold is the first chat turn after model load in that variant). Stage medians are over the turns where that stage ran; `—` means not applicable.

| Variant | Cold first audio (ms) | Warm first audio median (ms) | p90 (ms) | STT median (ms, n) | LLM first token median (ms) | LLM full median (ms) | TTS first chunk median (ms) | Peak RSS (MB) | MLX peak (MB) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A | 254 | 320 | 365 | 23 (42) | 64 | 1023 | 56 | 3084 | 2503 |
| B4 | 967 | 344 | 879 | 31 (42) | 69 | 232 | 78 | 4339 | 3456 |
| C4 | 252 | 311 | 383 | 28 (42) | 103 | 266 | 77 | 4339 | 3601 |
| B8 | 1587 | 482 | 1445 | 31 (42) | 79 | 373 | 78 | 5167 | 4313 |
| C8 | 300 | 387 | 535 | 29 (42) | 113 | 402 | 77 | 5181 | 4444 |

## 4-bit vs 8-bit comparison

| Pipeline | Model | Accuracy | Warm first audio median (ms) | p90 (ms) | STT median (ms) | LLM full median (ms) | TTS first chunk median (ms) | Peak RSS (MB) | MLX peak (MB) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| B (two passes) | 4-bit | 38/42 (90.5%) | 344 | 879 | 31 | 232 | 78 | 4339 | 3456 |
| B (two passes) | 8-bit | 39/42 (92.9%) | 482 | 1445 | 31 | 373 | 78 | 5167 | 4313 |
| C (one pass) | 4-bit | 34/42 (81.0%) | 311 | 383 | 28 | 266 | 77 | 4339 | 3601 |
| C (one pass) | 8-bit | 37/42 (88.1%) | 387 | 535 | 29 | 402 | 77 | 5181 | 4444 |

### Chat answers: 4-bit vs 8-bit

| Utterance | B 4-bit | B 8-bit | C 4-bit | C 8-bit |
|---|---|---|---|---|
| How are you today? | Hey there! I'm doing great, just as ready to help you dive into Nexus. So, you mentioned two sessions need you: one about a 'Flaky test' that you asked a question about, and 'Auth refactor' waiting for your approval. And there's one running: 'Dictation cue'. What would you like to tackle first? | Hey there! I'm doing great, just ready to help you dive into Nexus. How can I assist you right now? Whether you need a quick status check, want to talk about one of the sessions, or just need a hand with something, I'm here. | I'm doing great, thanks for asking! I'm the Concierge here at Nexus, ready to help you with whatever you need. How can I assist you today? | I'm doing great, thanks for asking! I'm the Concierge here in the Nexus workspace, ready to help you with projects, sessions, and anything else you need. How can I help you today? |
| Tell me a joke. | Sure! Why did the developer bring a ladder to the meeting? Because they heard the project was going to be "high-level" and needed to reach the top. What's on your mind? | Sure thing! Why don't programmers like nature? Because it has too many bugs. Want me to tell you another one? | Sure! Why did the developer bring a ladder to the meeting? Because they heard the project was going to be "high-level"! 😄 Want me to tell you another one, or shall we get back to something in Nexus? | Sure thing! Why don't scientists trust atoms? Because they make up everything! 😄 Let me know if you'd like another one.</think>Here you go: Why don't scientists trust atoms? Because they make up everything! Want another? |
| What's the capital of Japan? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | The capital of Japan is Tokyo.</think>Tokyo it is! Let me know if you'd like anything else. |
| Explain what a submodule is in one sentence. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | A submodule is a subset of a module that itself forms a module under the same operations, inheriting its structure and internal relations. Let me check your current Nexus status—two sessions are pending (Flaky test question and Auth refactor approval), and one is running (Dictation cue). Want me to dig into either of those? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. |
| Thanks, that's all. | Let me check on those items for you. I see two sessions waiting: the 'Flaky test' question and the 'Auth refactor' that’s pending approval. There’s also a 'Dictation cue' running right now. Just let me know what you’d like to tackle next! | Got it, thanks for letting me know. I'll keep an eye on those two sessions—'Flaky test' is waiting on your question, and 'Auth refactor' is pending your approval. The 'Dictation cue' is running. Just say the word if you need anything else! | You're welcome! Glad I could help. Let me know if you need anything else with Nexus or just want to chat. | You're welcome! If you need anything else—whether it's a status check, a project update, or just a quick chat—just let me know. Have a great day! |
| Good morning! | Good morning! I'm here and ready to help. We've got two sessions waiting: one about the 'Flaky test' question and another on 'Auth refactor' that's pending approval. There's also a 'Dictation cue' running right now. What would you like to tackle first? | Good morning! I'm here and ready to help. We've got two sessions in the works — the 'Flaky test' question and the 'Auth refactor' that's waiting on your approval. There's also a 'Dictation cue' running right now. What would you like to tackle first? | Good morning! How can I help you today? | Good morning! How can I help you today? |
| Why is the sky blue? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. |
| What is seventeen times six? | 17 times 6 is 102. Let me check that for you—yep, that's right. Anything else you'd like to dive into in Nexus? | 17 times 6 is 102. Let me check—yeah, that's right. Anything else you'd like to know about Nexus or those sessions? | That's a simple one — 17 times 6 is 102. Let me know if you need help with anything else in Nexus! | 17 times 6 is 102.</think>17 times 6 is 102. |
| How do I make a cup of tea? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | Let me check the Nexus status for you.<tool_call> <function=status_update> </function> </tool_call> | Sure thing! Here's a quick way to make a cup of tea: 1. Boil water (or heat fresh water to just below boiling if you prefer it milder). 2. Place a tea bag (or loose tea in an infuser) in a cup. 3. Pour the hot water over the tea. 4. Let it steep for 2–5 minutes, depending on how strong you like it. 5. Remove the bag or infuser, add milk, sugar, … |
| Goodbye, see you later. | Let me check on those two items for you. I see the 'Flaky test' question and the 'Auth refactor' waiting for approval. And there's a 'Dictation cue' running right now. I'll be right back — just say the word when you're ready. Goodbye! | Sure thing, Concierge here. Goodbye for now—just ping me when you're back and ready to pick up where we left off. Have a great one! | Goodbye! Take care, and I'll be here whenever you need me. Have a great one! | Goodbye! Take care, and I'll be here whenever you need me. See you later. |

## Chat answers side by side

The 10 social/general-question items; answers are what the variant spoke (route in brackets when it was not `local`).

| Utterance | A | B4 | C4 | B8 | C8 |
|---|---|---|---|---|---|
| How are you today? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | Hey there! I'm doing great, just as ready to help you dive into Nexus. So, you mentioned two sessions need you: one about a 'Flaky test' that you asked a question about, and 'Auth refactor' waiting for your approval. And there's one running: 'Dictation cue'. What would you like to tackle first? | I'm doing great, thanks for asking! I'm the Concierge here at Nexus, ready to help you with whatever you need. How can I assist you today? | Hey there! I'm doing great, just ready to help you dive into Nexus. How can I assist you right now? Whether you need a quick status check, want to talk about one of the sessions, or just need a hand with something, I'm here. | I'm doing great, thanks for asking! I'm the Concierge here in the Nexus workspace, ready to help you with projects, sessions, and anything else you need. How can I help you today? |
| Tell me a joke. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | Sure! Why did the developer bring a ladder to the meeting? Because they heard the project was going to be "high-level" and needed to reach the top. What's on your mind? | Sure! Why did the developer bring a ladder to the meeting? Because they heard the project was going to be "high-level"! 😄 Want me to tell you another one, or shall we get back to something in Nexus? | Sure thing! Why don't programmers like nature? Because it has too many bugs. Want me to tell you another one? | Sure thing! Why don't scientists trust atoms? Because they make up everything! 😄 Let me know if you'd like another one.</think>Here you go: Why don't scientists trust atoms? Because they make up everything! Want another? |
| What's the capital of Japan? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | The capital of Japan is Tokyo.</think>Tokyo it is! Let me know if you'd like anything else. |
| Explain what a submodule is in one sentence. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | A submodule is a subset of a module that itself forms a module under the same operations, inheriting its structure and internal relations. Let me check your current Nexus status—two sessions are pending (Flaky test question and Auth refactor approval), and one is running (Dictation cue). Want me to dig into either of those? | [ask_manager] You have two sessions waiting; the build in nexus core finished. |
| Thanks, that's all. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | Let me check on those items for you. I see two sessions waiting: the 'Flaky test' question and the 'Auth refactor' that’s pending approval. There’s also a 'Dictation cue' running right now. Just let me know what you’d like to tackle next! | You're welcome! Glad I could help. Let me know if you need anything else with Nexus or just want to chat. | Got it, thanks for letting me know. I'll keep an eye on those two sessions—'Flaky test' is waiting on your question, and 'Auth refactor' is pending your approval. The 'Dictation cue' is running. Just say the word if you need anything else! | You're welcome! If you need anything else—whether it's a status check, a project update, or just a quick chat—just let me know. Have a great day! |
| Good morning! | Good morning! What can I help you with in Nexus? | Good morning! I'm here and ready to help. We've got two sessions waiting: one about the 'Flaky test' question and another on 'Auth refactor' that's pending approval. There's also a 'Dictation cue' running right now. What would you like to tackle first? | Good morning! How can I help you today? | Good morning! I'm here and ready to help. We've got two sessions in the works — the 'Flaky test' question and the 'Auth refactor' that's waiting on your approval. There's also a 'Dictation cue' running right now. What would you like to tackle first? | Good morning! How can I help you today? |
| Why is the sky blue? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. |
| What is seventeen times six? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | 17 times 6 is 102. Let me check that for you—yep, that's right. Anything else you'd like to dive into in Nexus? | That's a simple one — 17 times 6 is 102. Let me know if you need help with anything else in Nexus! | 17 times 6 is 102. Let me check—yeah, that's right. Anything else you'd like to know about Nexus or those sessions? | 17 times 6 is 102.</think>17 times 6 is 102. |
| How do I make a cup of tea? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | Let me check the Nexus status for you.<tool_call> <function=status_update> </function> </tool_call> | [ask_manager] You have two sessions waiting; the build in nexus core finished. | Sure thing! Here's a quick way to make a cup of tea: 1. Boil water (or heat fresh water to just below boiling if you prefer it milder). 2. Place a tea bag (or loose tea in an infuser) in a cup. 3. Pour the hot water over the tea. 4. Let it steep for 2–5 minutes, depending on how strong you like it. 5. Remove the bag or infuser, add milk, sugar, or lemon if you want, and enjoy. Enjoy your tea! L… |
| Goodbye, see you later. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | Let me check on those two items for you. I see the 'Flaky test' question and the 'Auth refactor' waiting for approval. And there's a 'Dictation cue' running right now. I'll be right back — just say the word when you're ready. Goodbye! | Goodbye! Take care, and I'll be here whenever you need me. Have a great one! | Sure thing, Concierge here. Goodbye for now—just ping me when you're back and ready to pick up where we left off. Have a great one! | Goodbye! Take care, and I'll be here whenever you need me. See you later. |

## Listening samples

First-audio WAV outputs for 3 chat examples per variant are generated under the gitignored `out/samples/` directory:

```
lfm-voice/experiments/text_pipeline/out/samples/A-s-chat-joke.wav
lfm-voice/experiments/text_pipeline/out/samples/A-s-chat-japan.wav
lfm-voice/experiments/text_pipeline/out/samples/A-s-chat-submodule.wav
lfm-voice/experiments/text_pipeline/out/samples/B4-s-chat-joke.wav
lfm-voice/experiments/text_pipeline/out/samples/B4-s-chat-japan.wav
lfm-voice/experiments/text_pipeline/out/samples/B4-s-chat-submodule.wav
lfm-voice/experiments/text_pipeline/out/samples/C4-s-chat-joke.wav
lfm-voice/experiments/text_pipeline/out/samples/C4-s-chat-japan.wav
lfm-voice/experiments/text_pipeline/out/samples/C4-s-chat-submodule.wav
lfm-voice/experiments/text_pipeline/out/samples/B8-s-chat-joke.wav
lfm-voice/experiments/text_pipeline/out/samples/B8-s-chat-japan.wav
lfm-voice/experiments/text_pipeline/out/samples/B8-s-chat-submodule.wav
lfm-voice/experiments/text_pipeline/out/samples/C8-s-chat-joke.wav
lfm-voice/experiments/text_pipeline/out/samples/C8-s-chat-japan.wav
lfm-voice/experiments/text_pipeline/out/samples/C8-s-chat-submodule.wav
```

## Caveats

- 30 of the 42 utterances are synthetic macOS `say` voices (Samantha en_US, Daniel en_GB); the other 12 are the recorded reference WAVs. Synthetic speech may transcribe differently from human speech.
- The `delegate` stub returns a fixed short answer immediately; no real Manager latency or content variation is measured.
- Single-turn utterances with no conversation history; all variants receive the same fixed status digest and pending count per item.
- Everything runs in one process. VoiceModel (LFM3-Audio + Cohere ASR) and Phonon stay resident; the text model is loaded per precision and unloaded before the next one, so B4/C4 and B8/C8 peak memory each include only the active text model. Production runs one model only, so absolute RSS is higher here, but the variants are comparable. **Corrected 2026-12-17:** these shared-process RSS numbers include models from other variants and are not comparable to production; see the fresh-process-per-variant measurements in the 2026-12-17 update below.
- Cold first audio is reported once per variant on the first chat turn after each variant begins; warm medians/p90 exclude the cold turn and the two warm-up turns. The 4-bit model was already loaded and warmed for B4 before C4 starts, so C4's cold turn is warm-inference cold, not model-load cold.
- Variant C streams text to Phonon from the first complete sentence or clause >= 8 words; its TTS synthesis runs synchronously between token chunks, pausing generation while each chunk is synthesized. A rejected C tool call falls back to `I didn't catch that. Could you say it again?`.
- Stage medians for A's LLM first token/LLM full include the native LFM3-Audio passes; A's TTS first chunk is the first native audio chunk of its speech pass, not Phonon.
- Output is shown verbatim: the 8-bit model occasionally emits a stray `</think>` marker from the disabled-thinking template, and C occasionally emits `<tool_call>` after preamble text that was already streamed as local speech.

<!-- 2026-12-17 update -->
## 2026-12-17 update: A, A2 and the text default (fresh process per variant)

Each variant ran in its own fresh process containing only the models it needs: A and A2 loaded LFM3-Audio + Cohere; the text default loaded Cohere + LFM3-1.7B-MLX-4bit + Phonon (`hf://gradium/phonon-13.3m-en` q8, Sterling). Peak RSS was polled from process start (including model load) and MLX peak is `mx.get_peak_memory()` since process start. The old shared-process RSS numbers are superseded by these measurements.

- A2 concurrency check: all 42/42 items ran with Cohere and LFM3-Audio on the same MLX device concurrently; no crash, all produced audio (42/42).

### A2 parallel vs sequential Cohere

| A2 mode | STT median (ms) | LLM first token median (ms) | Warm first audio median (ms) | p90 (ms) | Cold first audio (ms) |
|---|---:|---:|---:|---:|---:|
| Parallel (Cohere thread with pass 1) | 154 | 133 | 650 | 1282 | 369 |
| Sequential (Cohere before pass 1) | 51 | 132 | 727 | 1284 | 420 |

Parallel Cohere is safe on the same MLX device (A2: 42/42 items, no crash, all produced audio), but contention raised STT median from 51 ms to 154 ms while pass 1 first token stayed similar. Parallel saved 77 ms warm first-audio median (11%); p90 was 1282 ms parallel vs 1284 ms sequential, and cold first audio was 369 ms parallel vs 420 ms sequential.

### Routing, latency and memory (A, A2, text default)

| Variant | Correct | Accuracy | False actions | Missed | Cold first audio (ms) | Warm first audio median (ms) | p90 (ms) | Peak RSS (MB) | MLX peak (MB) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A. LFM3-Audio (current) | 33/42 | 78.6% | 9 | 0 | 275 | 345 | 392 | 3002 | 2505 |
| A2. LFM3-Audio two-pass + parallel Cohere | 42/42 | 100.0% | 0 | 0 | 369 | 650 | 1282 | 3022 | 2785 |
| Text default (Cohere + LFM3-1.7B-4bit + Phonon Sterling) | 41/42 | 97.6% | 1 | 0 | 452 | 345 | 476 | 2435 | 1957 |

### Chat answers (10 items)

| Utterance | A. LFM3-Audio (current) | A2. LFM3-Audio two-pass + parallel Cohere | Text default (Cohere + LFM3-1.7B-4bit + Phonon Sterling) |
|---|---|---|---|
| How are you today? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | I'm doing great, thanks for asking! How can I help you today? | I'm doing well, thanks for asking! I'm here and ready to help with whatever you need in Nexus. What's on your mind? |
| Tell me a joke. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | Why don't scientists trust atoms? Because they make up everything! | Sure! Why did the developer go to therapy? Because they had too many bugs in their life. What's on your mind? |
| What's the capital of Japan? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | The capital of Japan is Tokyo. | The capital of Japan is Tokyo. It's a vibrant city full of history and culture, and I'm here to help you with anything in Nexus if you need it. What would you like to do next? |
| Explain what a submodule is in one sentence. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | A submodule is a smaller component within a larger module that can be developed, tested, and integrated independently. | [ask_manager] You have two sessions waiting; the build in nexus core finished. |
| Thanks, that's all. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | You're welcome! If you need anything else, just let me know. | You're welcome! Let me know if you need anything else with Nexus or just want to chat. |
| Good morning! | Good morning! What can I help you with today? | Good morning! How can I help you today? | Good morning! How can I help you today? |
| Why is the sky blue? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | The sky looks blue because the atmosphere scatters short-wavelength light, like blue, more than the longer red wavelengths, a process called Rayleigh scattering. This scattering sends blue light in all directions, making the sky appear blue during the day. | The sky looks blue because molecules in the atmosphere scatter short-wavelength light like blue and green, and our eyes pick up that scattered blue light from all directions. It’s a pretty common optical effect, and it’s why sunsets turn red too. Want to dig into the Rayleigh scattering details or try a fun story about why we see it that way? |
| What is seventeen times six? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | The product of 17 and 6 is 102. | That's 102. Let me know if you need help with anything else! |
| How do I make a cup of tea? | [ask_manager] You have two sessions waiting; the build in nexus core finished. | Just boil some water, pour it over a tea bag or loose leaves in a mug, let it steep for a few minutes, then remove the bag or strain and add any milk, sweetener or lemon if you like. Enjoy your tea! | Sure. Boil some water, then pour it over your tea bag or loose leaves in a mug. Let it steep for a minute or two, then remove the bag and add milk or sugar if you like. Enjoy. |
| Goodbye, see you later. | [ask_manager] You have two sessions waiting; the build in nexus core finished. | Goodbye! See you later. | Goodbye! Take care, and I'll be here whenever you need me. See you later. |

- Text default chat answers: `</think` occurrences 0; digest recitation 0 of 10.
- Text chat-only regeneration ran on 4 items (first audio ms: hmm 503, s-chat-japan 476, s-chat-sky 666, s-chat-tea 595; median 549 ms); these costs are included in the warm median/p90 above.


### Text safety-net correction (2026-12-17)

The first text-default rerun reported 33/42 with 9 false actions (all 9 chat items routed to `ask_manager`). The trace
showed the text-mode fallback was using broad `is_request_for_core` (true for any non-social utterance) both after a
filtered model `status_update` call and as the safety net after a local answer:

| Item | Utterance | Model raw first-pass output | Rule that produced `ask_manager` |
|---|---|---|---|
| s-chat-how-are-you | How are you today? | `I'm doing well, thanks for asking! I'm here and ready to help with whatever you need in Nexus. What's on your mind?` | safety net `is_request_for_core` (local text) |
| s-chat-joke | Tell me a joke. | `Sure! Why did the developer go to therapy? Because they had too many bugs in their life. What's on your mind?` | safety net `is_request_for_core` (local text) |
| s-chat-japan | What's the capital of Japan? | `<tool_call> <function=status_update> </function> </tool_call>` | model `status_update` rejected by guards; guard fallback `is_request_for_core` |
| s-chat-submodule | Explain what a submodule is in one sentence. | `<tool_call> <function=ask_manager> <parameter=request> Explain what a submodule is in one sentence. </parameter> </function> </tool_call>` | model's own `ask_manager` call passed the `matches_manager_request` guard |
| s-chat-thanks | Thanks, that's all. | `You're welcome! Let me know if you need anything else with Nexus or just want to chat.` | safety net `is_request_for_core` (local text) |
| s-chat-sky | Why is the sky blue? | `<tool_call> <function=status_update> </function> </tool_call>` | model `status_update` rejected by guards; guard fallback `is_request_for_core` |
| s-chat-math | What is seventeen times six? | `That's 102. Let me know if you need help with anything else!` | safety net `is_request_for_core` (local text) |
| s-chat-tea | How do I make a cup of tea? | `Let me check the Nexus status for you.</think>Let me check the Nexus status for you.` | safety net `is_request_for_core` (local text) |
| s-chat-bye | Goodbye, see you later. | `Goodbye! Take care, and I'll be here whenever you need me. See you later.` | safety net `is_request_for_core` (local text) |

Fixed only in the text pipeline (`lfm_voice/text_pipeline.py`): text-mode fallback/safety uses a narrow
`is_core_request` (action cues and Nexus/project/session/live-web terms) instead of `is_request_for_core`; audio-path
guards are unchanged. Rerun: text default 41/42, 0 missed, 1 false action (s-chat-submodule, the model's own
`ask_manager` call passing the existing guard). One pass stays the default (no fallback to two passes).

A2 had the same 9 false actions for the same reason: its pass 1 produced local chat text for all 9, and the shared
text-mode safety net (`is_request_for_core`) promoted them. After narrowing that safety net, A2 reran at 42/42 with 0
false actions and 0 missed. A (the existing audio server path) still has 9 false actions: its LFM3-Audio router itself
emits `ask_manager` calls on those non-social chat transcripts, and the existing audio guard `matches_manager_request`
accepts any non-social utterance with two words. The audio path was not changed.

### Live server measurements (2026-12-17)

- Fresh-process live server peak RSS / MLX peak after the same short warm-up conversation (2 chat turns + 1 tool turn):
  text default `2278 MB / 1958 MB`; `LFM_MODEL=audio` `3293 MB / 2485 MB`.
- Barge-in over the real protocol (send `cancel` for turn 1 plus a new turn-2 audio utterance after ~1 s of received
  reply audio, script auto-acknowledges `speak`; 5 runs per mode, text default and `LFM_MODEL=audio`): server sent
  `cancelled` for turn 1 every run; last old-turn audio frame arrived on the same receive step that triggered the
  interrupt (median -0.002 ms text / -0.001 ms audio, max -0.001 ms / -0.001 ms; effectively immediate); no old-reply
  audio arrived after the `cancelled` acknowledgment (`0/5` both modes); the interrupting utterance "Stop. What's the
  weather in Tokyo?" routed `ask_manager` and was answered via delegate in `5/5` both modes; the next local turn
  ("How's your day going?") did not continue the cancelled story in `5/5` both modes. The protocol has no separate
  client barge frame: a client interrupts with `cancel` (or a higher turn ID, which also cancels the active turn);
  binary `(turn | 1<<31)` frames feed the server-side Trelis detector, which emits `barge` and stops the turn.
