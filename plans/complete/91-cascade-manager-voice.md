# 91. Cascade Manager voice: Core-side STT/TTS with MiniCPM5 on hamming

State: complete (2026-12-28, user decision); MiniCPM5 stays the voice model. Step 3 (c)'s slow turns and the planned
latency mitigations below were not finished.

Goal (user, 2026-12-19): a local Manager voice that comes as close to GPT-Live as possible: fast replies, good
understanding of casual speech, good tool sense (hand work to the Manager, stay conversational while it runs,
weave results in). Hardware is fixed for now: `hamming` (M4 Mac mini, 16 GB, tailscale `100.96.162.55`).
Follows [88](../88-duplex-voice-front.md); the LFM3 engine in `nexus-full-duplex` (branch `lfm3-engine`) stays as
the reference and fallback.

## Architecture (user decision 2026-12-19)

- hamming runs only the assistant LLM: MiniCPM5-15B-A2.5B target-only
  (`/Users/santa/repos/voice-cascade-bench/minicpm5-mlx`, mlx-vlm, no drafter) on `100.96.162.55:8081` is the
  cascade default. Inkling 2 Mini (`/Users/santa/repos/voice-cascade-bench/inkling-2bit`, previous default) and
  Loyal 6GB (`LoyalAI/loyal-6gb`, 27B ternary TQ1_0, 6.16 GB GGUF on llama-server, model id `loyal`) stay
  selectable via config. The URL and model are configurable so the model can be swapped.
- Nexus Core does everything else, so phone clients get it too: VAD (Silero) + Smart Turn v3.2, the
  backchannel detector, Cohere STT (`mlx-community/cohere-transcribe-2.0-nano-8bit`) and Phonon TTS
  (`gradium/phonon-40m-en`), streamed per clause.
- The Manager is unchanged. The voice model has one tool, `delegate(text)`; results come back asynchronously.
- TUI is half duplex (mic muted while the model speaks, a key barges in); full duplex is Rune only.

## Status

- [x] 1. Loyal served on hamming (2026-12-19). The official patched llama.cpp falls back to CPU for TQ1_0
      (4.3 tok/s); Beomi's Metal fork (`loyal-6gb-metal` `5bcba37`) gives 15.5 tok/s decode, ~68 tok/s prefill
      on 1.5k tokens, warm TTFT 0.48 s with a fully cached prompt, cold 19 s. Flags: `--ctx-size 16384
      --ubatch-size 256 -ctk q8_0 -ctv q8_0 -t 8 --flash-attn on --jinja --reasoning-format deepseek
      --parallel 1`, card sampling. Table: `hamming:~/repos/voice-cascade-bench/results/loyal_tuning.md`.
- [x] 2. Behavioural replay of the GPT-Live call `20261219-123127-live` (`~/repos/voice-cascade-bench-mac`
      `47f5bf3`, `results/replay.md`, WAVs in `results/wavs/`). Delegated on the same 6 turns as GPT-Live in 4/4
      runs, recheck on challenge 4/4, no mechanism talk; clarifying question only 1/4; sometimes says "still
      loading" on late result turns. Latency is the gap: TTFT median ~1.7–2.6 s on user turns, ~3 s on result
      turns (GPT-Live ~0.3 s), because small prefills of 20–60 tokens take 0.5–3 s on this M4.
      User said go (2026-12-19).
- [ ] 3. Core `cascade` mode, in parts:
      (a) [x] `nexus/manager/live/turn.py`: Silero VAD + Smart Turn v3.2 on ONNX Runtime (CPU), re-checked
      every 200 ms in a pause; ~9 ms per decision;
      (b) [x] `nexus/manager/live/cascade_brain.py`: Loyal conversation, `delegate`, async results, announcement
      policy, guard, dedupe, history hygiene, prefill hook, `retract_last_turn()`;
      (c) [x] prefill (hamming `voice-cascade-bench` `aad3d3c`): Loyal is hybrid recurrent (49 GDN + 16 attention
      layers), so the cache is reused only when a prompt extends the cached one exactly. Core now warms with
      `/apply-template` + an exact cut + `/completion n_predict 0`, prefills results on arrival, and never
      abandons an in-flight prefill (closing the connection kept the single slot busy for up to 14 s); one
      prefill at a time, newest wins, replies wait up to 1.5 s. Server flags unchanged. e2e at 1× on the real
      recording: first audio 0.6–1.6 s on 5 of 9 answered turns, 2.6–5.0 s on the rest (prefill waits up to
      1.5 s, longer user turns). Open: get the slow turns under ~1.5 s (e.g. prefill more often during speech,
      drop the wait when the prefill is far behind);
      (d) [x] `nexus/manager/live/cascade.py` adapter: audio socket, resampling, STT, Phonon per clause, cached
      acks, barge-in, recording (`<stamp>-cascade/`, `turn.timing`); fragment merging (a resume within 1.5 s
      before reply audio joins the turn; delegations held until the turn commits); `manager.mode = "cascade"`,
      `manager.cascade_url`, `manager.cascade_model`. e2e: `nexus-core/scripts/cascade_e2e.py`
      (`NEXUS_CASCADE_E2E=1`): 16 detector turns merge into the recording's 10 user turns;
      (e) [x] TUI + Rune mode option (interface `4c0b7ef`, TUI `a3b24f5`, Rune `9c0cab5`); the TUI keeps its echo
      guard (half duplex) and `manager.talk` barge key; ledger row added;
      (f) [x] backchannel detector (`pipecat-ai/backchannel-detector`, pinned `backchannel-fp32.onnx`, 734k params,
      CPU ONNX in `nexus/manager/live/backchannel.py`) for barge-in vs "mm-hm" (seam:
      `CascadeVoice._is_backchannel`), with a short STT word-list fallback at turn end; barge-in now triggers at
      250 ms VAD onset (no Smart Turn wait). Rune ducks playback locally on speech onset, always streams the
      real mic, un-ducks on Core `resume`, and falls back to local clear + `/api/manager/cancel` after 600 ms.
- [x] 4. Live check by the user against GPT-Live with recorded calls.
- [x] 5. Inkling 2 Mini replaces Loyal as the cascade default (user decision 2026-12-19). Inkling 2 Mini 2-bit
      (`/Users/santa/repos/voice-cascade-bench/inkling-2bit`) on mlx-vlm at `http://100.96.162.55:8081/v1`
      (APC on, memory-only) is the default `manager.cascade_model`; `manager.cascade_backend` is `"mlx"` (default)
      or `"llamacpp"` (Loyal), and `manager.cascade_reasoning_effort` defaults to `"none"` (user decision
      2026-12-19). mlx requests send top-level `reasoning_effort`, drop llama.cpp's `chat_template_kwargs` /
      `cache_prompt`, use `max_tokens` 400 and no `<|end_message|>` stop, and ignore `reasoning_content` for speech.
      mlx has no `/apply-template` or `/completion n_predict 0`, so warm/partial prefills are no-ops; result prefetch
      POSTs the full next-turn messages+tools to `/chat/completions` with `max_tokens: 1, stream: false` and the same
      `reasoning_effort`, keeping one-at-a-time/newest-wins/no-abandon discipline. Compaction summary uses the same
      backend parameters. Prompt: "give one brief acknowledgement ... and then stop" became "call the delegate tool
      immediately. Never say the same acknowledgement twice..." (`cascade_prompt.py`); a trial "a short spoken
      acknowledgement ... may accompany the call" clause biased ack-only replies and was dropped.
      Measured (2026-12-19, live endpoint): prompt-fixed benchmark replay gave 5 calls / 1 duplicate-result, TTFT
      median 3.17 s, p90 6.39 s; with the old prompt 1 call. Rerun with the new prompt, `--reasoning-effort none
      --max-tokens 400`: 4 calls, 0 duplicates, 2 unmatched results, TTFT median 4.11 s, p90 9.16 s, min 2.12 s,
      max 16.68 s, reasoning_content median 184 chars (max 795). Real-time e2e (`NEXUS_CASCADE_E2E=1
      NEXUS_CASCADE_E2E_SPEED=0.5`; 10 captions): 4 spoken replies, 2 delegations, first audio 3.35-9.83 s (median
      ~6.1 s); the default-speed e2e feeds audio 4x faster than real time and completed 0 replies. Loyal plan
      baseline: 0.6-1.6 s first audio on 5 of 9 answered turns, 2.6-5.0 s on the rest.
      Reasoning experiments on top of default `none` (reported, none kept): assistant prefill closing the reasoning
      block (`continue_final_message: true` + empty final assistant message) removed reasoning (0 chars) and cut
      replay TTFT median to 1.16 s (p90 1.55 s) but produced 0 tool calls in 16/16 turns -> unreliable.
      `thinking_budget` with explicit `<|content_thinking|>`/`<|end_message|>` tokens and `enable_thinking: true`:
      budget 0 looped "The\nThe..." for 20 s+ (`finish=length`); budget 4 shortened reasoning (median 28 chars, TTFT
      median 3.18 s, p90 7.79 s) but gave only 2 tool calls and 2 empty replies -> unreliable; budget 12 probes gave
      2/2 calls, not kept. `reasoning_effort: none` alone still emits reasoning_content (the mlx template ignores
      `enable_thinking`). Default stays `"none"`.

- [x] 6. MiniCPM5-15B-A2.5B replaces Inkling 2 Mini as the cascade default (user decision 2026-12-19).
      Target-only MiniCPM5 (`/Users/santa/repos/voice-cascade-bench/minicpm5-mlx`, mlx-vlm, no drafter) beat Inkling
      decisively; hamming `results/minicpm_tuning.md` (APC on, `--prefill-step-size 512`): cold prefill 3.179 s @
      452 tok/s vs Inkling 7.125 s, repeat TTFT 0.203 s vs 0.405 s (content 1.77 s), next-turn TTFT 0.317 s vs
      0.698 s, result-turn TTFT 0.417 s vs 1.356-3.274 s, decode 44.0-51.3 tok/s vs 19.4-24.6, reasoning chunks 0
      vs 16-38, tool calls streaming 3/3 and multi-turn ok, RSS 5.3 GB with 1.7 GB free. Replay (16 turns,
      non-thinking, max_tokens 400): TTFT median 0.57 s, p90 0.72 s, min/max 0.33/1.52 s; 5 calls, 0 errors, 0
      empty replies, unmatched results turns 8, 15. DSpark drafter slowed decode to 24.3-37.9 tok/s and is left off.
      Core config: `manager.cascade_model` defaults to the MiniCPM path, `manager.cascade_backend = "mlx"`,
      `manager.cascade_extra_body = { enable_thinking = false, temperature = 0.7, top_p = 0.8, top_k = 20,
      presence_penalty = 1.5 }` (MiniCPM non-thinking card sampling) is merged into every mlx request (replies, result
      prefetch, compaction), and `manager.cascade_reasoning_effort` defaults to `""` (not sent). Inkling users set
      `cascade_model` to the Inkling path, `cascade_reasoning_effort = "none"`, and Inkling's sampling in
      `cascade_extra_body`; Loyal users set `cascade_backend = "llamacpp"` and `cascade_model = "loyal"`.
      Live e2e pending (endpoint busy with the builder's DSpark re-check).
- [x] 7. MiniCPM5 prompt fix (2026-12-19): MiniCPM5 never called `delegate` with the Inkling wording. Rewrote
      `cascade_prompt.py` so computer/projects/sessions/files/live info/web/dates/messages/device actions/reminders
      call `delegate` immediately, while keeping the result-turn and no-markdown speech rules and narrowing the
      clarifying-question rule. `scripts/cascade_delegate_check.py` (env-gated live check) passed **36/36**
      delegate phrases and **9/9** non-delegate phrases on the live `:8081` MiniCPM5 server; replay of the GPT-Live
      recording made 7 delegate calls (weather, sessions, doubled checks) with TTFT median ~0.5 s.
- [x] 8. DSpark drafter rechecked and dropped (2026-12-19): wired correctly, but on the M4 a width-4 MoE verify costs
      ~2.1 decode steps and a full round ~2.7–3.0, with ~2 tokens accepted, so it is slower in mlx-vlm and in latest
      llama.cpp alike (hamming `voice-cascade-bench` `results/dspark_profile.md`).
- [x] 9. Cleanup (user decision 2026-12-19): MiniCPM5 MLX target-only is the only model kept on hamming; Loyal 6GB,
      Inkling 2 Mini, the DSpark drafter, their GGUFs/builds/venvs and the `local.loyal-llm` / `local.inkling-llm`
      launchd jobs are deleted. Bench scripts and results stay.
- [x] 10. Fresh conversation per call and refusal guard (user decision 2026-12-19): a live call after an old-prompt
      call copied the previous assistant refusal, so every new Cascade and GPT-Live call now starts with only the
      system prompt/instructions plus `<soul>` and `<user_memory>`; previous-call messages, `<previous_calls>`,
      `history.jsonl` writes and persisted summaries are gone (within-call compaction stays). Cascade discards a
      reply whose first clause claims no access to the computer/projects/sessions/files, logs it, and re-requests the
      same turn with `tool_choice: "required"` (a second refusal is discarded too). `cascade_prompt.py` now names
      `delegate` as able to see the computer/projects/sessions/files, set reminders and look up live info/news/web/
      dates/messages/device actions, says to ignore earlier refusals, and narrows clarifying questions. Live
      `scripts/cascade_delegate_check.py` (including the multi-question phrase, "Can you go check what sessions are
      running right now?" and a prior-refusal history case) passed **45/45** delegate (the history case delegated via
      the required-tool-choice guard) and **9/9** non-delegate.
- [x] 11. Muse and Cascade 3 tried, MiniCPM5 kept (user decision 2026-12-28). Muse-Glimmer-1.5-30B Ora 2.5bpw (dense,
      llama.cpp) wrote 8.1 tok/s and took 18–19 s on a cold ~1.15k prompt. Nemotron-Labs-Cascade-3-30B-A3B TCQ 1.75-bit
      (mlx-lm, thinking off): replay TTFT median 0.53 s (max 3.85 s), 34–37 tok/s, cold 1,544-token prompt 13.0 s, but
      `cascade_delegate_check.py` only 13/45 delegate (9/9 non-delegate); the best of five prompt/sampling variants
      reached 33/42. Its DFlash2 drafter was not tested. Both models are deleted from hamming; `local.minicpm-llm`
      serves `:8081` again and passes 45/45 and 9/9.
      Muse-Glimmer-1.5-30B Uncensored RCO IQ2_XXS_RL (9.8 GB, llama.cpp, effort low) was then tried with the DFlash-2
      drafter (Q4_0, `--spec-draft-n-max 4`): it fits at 16K context; decode 7.9 tok/s alone, 8–19 tok/s with the
      drafter; but a cold 1,916-token prompt takes 31–34 s and it thinks before speaking (first words 4.0 s on a
      result turn, 23.7 s on one follow-up). The delegate check was stopped early at 15/15 (first five phrases). Deleted too; MiniCPM5
      stays (user decision 2026-12-28).

## Latency mitigations (planned)

Prefill the user's words while they speak (interim STT → KV cache), prefill each Manager result on arrival, warm
the system prompt at call start, play a cached ack clip on delegation turns. Target after that: ~0.8–1.3 s to
first audio.
