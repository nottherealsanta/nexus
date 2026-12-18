# 86 — Manager voice: choose text pipeline or LFM3-Audio, with natural interruptions

State: **landed 2026-12-18** (`2de9b4d0`): T + `combo` end of turn + Trelis. Open: live check with the user (step 7 / plan 84 step 6) after a Core restart, and the not-started 10d. Written 2026-12-17. Builds on [84](84-lfm-manager-voice.md) (LFM voice) and
[85](complete/85-lfm-tier1-manager.md) (Core's Tier 1). Report so far:
[`reports/manager-text-pipeline-2026-12-16.md`](../reports/manager-text-pipeline-2026-12-16.md).

The Manager's local voice server (`lfm-voice/`) is the Concierge: it hears the user, chats, reads the status, and
hands everything else to the Manager (Luna) in Core. Two candidates remain. This plan fixes the known defects in both,
adds what neither has (**resume after an interruption**), builds one evaluation that tests everything, and ends
with a decision. The losing candidate stays selectable (`LFM_MODEL`), not deleted.

| | **T — text pipeline** (current default, `LFM_MODEL=text`) | **A2 — LFM3-Audio, Cohere transcript** (`LFM_MODEL=audio2`, new) |
|---|---|---|
| Hears | Cohere Transcribe 2 Nano (MLX 8-bit) turns every clip into text | LFM3-Audio 2B (MLX 4-bit) hears the raw audio; Cohere transcribes the same clip at the same time |
| Routes and chats | `LiquidAI/LFM3-1.7B-MLX-4bit`, one pass with tools | LFM3-Audio, one interleaved pass with tools (chat answered directly in audio) |
| Speaks | Phonon `gradium/phonon-13.3m-en` q8, voice Sterling (`6MFfc37kq0sBjBjy`), 1.5× stretch | LFM3-Audio's own voice (pass 2 only for Manager answers and the status digest), 1.5× stretch |
| Tone | Lost (text only in, no emotion control out) | Hears tone; can answer expressively |
| Measured so far (42 items) | 41/42 correct, 0 missed, 1 false action; first audio 345 ms median, 476 ms p90; RSS 2.3–2.7 GB | 42/42, 0 missed, 0 false; first audio 650 ms median, 1282 ms p90; RSS 3.0 GB (harness only, not a server mode) |

`A` (the old three-pass LFM3-Audio path, `LFM_MODEL=audio`) is the baseline: 33/42, 9 false actions, 345 ms, 3.3 GB.

## What the user wants (2026-12-17)

1. It **feels natural**. Short spoken answers, no filler, no repetition, no reading the session list unprompted,
   silence when the user only says "hmm" or coughs.
2. **Interruptions are handled very well.** In particular: ask for a long story, interrupt with a question; the voice
   answers the question and then **carries on with the story from where it was cut off**. Stop means stop, a new
   direction means a new direction, "mm-hm" is not an interruption.
3. **Any kind of question works**: everyday questions, and questions about specific projects, running sessions, new
   sessions, approvals and questions waiting, the state of Nexus.
4. **Everything is tested**, and the choice between T and A2 is made from the results, not guessed.
5. This file is the full brief for a new implementation session. Nothing here is built yet.

## Where things stand (read before starting)

- `main` has T as the default (`lfm-voice/lfm_voice/text_pipeline.py`, `models.py`, merge `7e03c21a`, follow-up
  `d5ec9d80`), `LFM_MODEL=audio` and `omni` still work, Core's supervisor needed no change.
- An unfinished fix is **uncommitted** in worktree `/Users/santa/repos/nexus-lfm-text-pipeline` (branch
  `lfm-text-pipeline`, at `main`'s `d5a49d38`): prompt edits in `lfm-voice/lfm_voice/manager_tools.py`
  (`CONCIERGE_TEXT_SYSTEM`, `CONCIERGE_TEXT_CHAT_SYSTEM`) and unwired `TextSanitizer` scaffolding (`seen_text`,
  `stop`) in `text_pipeline.py`. Untested; review or redo, do not assume it works.
- The live test scripts from 2026-12-17 are in `/tmp/voice-e2e/` (`run_live.py`, `supplement.py`,
  `transcribe_outputs.py`, `rerun_scenarios.py`, results JSON, 131 output WAVs, `samples/`). `/tmp` is scratch: copy
  what is useful into the repo (step 2) before it is cleaned up.
- The user's running Core runs an old LFM server (pid 47141, port 60697, started 2026-12-16 22:09). Core restarts the
  server only on the next audio Manager call after it has died (`nexus-core/nexus/manager/lfm/lifecycle.py:32-37`,
  `nexus-core/nexus/server.py:2963-2968`, `supervisor.py:44-83`). Never touch it from tests; switch it only at the end.
- Phonon 13.3m-en is CC BY-NC 4.0, accepted by the user 2026-12-16. The HF gate is accepted on the user's account.

## How interruptions work today (facts, with locations)

- **Client** (`nexus-voice` crate, used by the TUI and Rune desktop on macOS): VPIO echo cancellation, energy VAD and
  TurnSense end of turn. During playback, after a 600 ms grace from the first audible sample
  (`nexus-voice/src/session.rs:28-48`), it sends 20 ms barge frames `(turn | 1<<31)` to the server.
- **Server** (`lfm-voice/lfm_voice/server.py`): Trelis classifies barge frames (`check_barge`, ~line 320); a `barge`
  stops the turn (`stop_turn`) and emits `{"type":"barge"}`. A new input turn with a higher id also cancels the active
  turn and emits `cancelled` (~lines 446-452). `cancel` does the same on request.
- **History**: a turn enters history only when the client sends `heard` after playback finished (~lines 420-427).
  `recent` keeps the last 3 turns (`deque(maxlen=3)`, line 299); the opening question is kept even if interrupted
  (~line 463). **An interrupted reply is never stored**, so neither candidate knows what it was saying. This is why
  "continue the story" cannot work today.
- **Core proxy** (`nexus-core/nexus/manager/lfm/proxy.py`): a new non-barge input turn clears all pending Manager
  answers (`voice.pending.clear()`, line 105) and `cancel` drops that turn's (line 103). The Luna turn keeps running
  in Core, but **its answer is thrown away** if the user speaks while the Manager works.
- Measured 2026-12-17 (T, 10 runs): cancel acknowledged in 5.5–7.5 ms, no old audio after it, the interrupting request
  routed and answered, the next turn did not continue the cancelled reply (because it was forgotten, see above).

## Known defects to fix first (T unless noted)

From the 2026-12-17 live run (99 turns, Cohere re-transcription of the audio as evidence):

1. **Answers spoken twice.** Root cause traced: the 1.7B model writes two answer attempts in one completion
   separated by a stray `</think` (often without `>`); `TextSanitizer` strips the tag and joins both. Fix: treat a
   stray close-think after answer text as end of answer and stop generation; keep the first attempt (if the first is
   empty or only a preamble, keep the second). Seen on sky (30.7 s of audio), tea, submodule, goodbye, "capital of
   Spain", "2 plus 2 is 4.2 plus 2 is 4".
2. **Too long, filler.** Half of local answers end with "Let me know if you need anything in Nexus", "I'm here and
   ready to help", "What's on your mind?". Some claim "Let me check that for you" with no check. Fix: prompt, plus a
   hard cap of 2 spoken sentences for chat (stop generation at the end of sentence 2; do not split on decimals like
   `4.2`), plus a pre-speech filter that drops generic offers and fake-action sentences. Filtering must happen before
   audio is synthesized, including in the regeneration path.
3. **Digest recited unprompted.** "No." with nothing pending, "hmm", silence and noise read out the sessions. Fix:
   put the digest in the prompt only when the transcript is a status or session question; otherwise give the model
   only a one-line count ("2 sessions need you").
4. **Filler, silence and noise act or speak.** "Uh" (heard "Oh") and a cough (heard "Ah") were delegated as pending
   replies; silence and noise produced the digest. Fix: an empty, punctuation-only or filler-only transcript
   (`hmm, uh, um, oh, ah, mm, er`, repeated or combined) takes no action and speaks nothing, checked before the
   pending-reply and status rules. A silent turn is `{"type":"done","text":""}` with no audio (valid per
   `PROTOCOL.md`; the text path never raises "No speech was generated"); history skips it. Verify the client
   (`nexus-voice` session) accepts a `done` with no audio and returns to listening.
5. **Status loses to pending.** "Anything need me?" with a digest and pending=2 was delegated. Fix: a status
   request with a digest is always `status_update`, before the pending-reply rule and in `guard_calls`.
6. **Kept as is (decided 2026-12-17):** "Option two" / "Use Postgres" with nothing pending go to the Manager; Core
   decides. Cohere hears "Postgres" as "postgrows"; Core's phonetic match still answered correctly. Note it, no fix.
7. **A2 (port from the harness):** its first audio (650 ms) is slower than A's (345 ms) despite fewer passes. Find
   out why (holding audio until it is clear there is no tool call; interleaved-mode start cost; GPU contention with
   Cohere) and fix before comparing. Parallel Cohere saved only ~11% warm; keep whichever of parallel/sequential is
   faster after the fix.

## New behavior: interruptions that feel natural

Both candidates get the same behavior; the logic is shared, model-independent code in `lfm-voice` (one module, e.g.
`lfm_voice/interrupts.py`), so the comparison measures the models, not two implementations.

### What the server must know: what the user actually heard

The server sends audio faster than real time and the client buffers it, so "what was generated" is not "what was
heard". Add one field to the protocol: when playback is cut (barge, local VAD stop, or a new turn), the client sends
`{"type":"playback_stopped","turn":N,"played_ms":<ms of this turn's audio actually played>}` (the message exists;
`played_ms` is new and optional). The server keeps, per turn, the text of each spoken chunk and its audio sample
range, so it maps `played_ms` to "heard up to here" (sentence and word). T knows chunk boundaries exactly (Phonon
per sentence); A2 maps from interleaved text/audio tokens, which is approximate. Without `played_ms` (old clients), the server estimates
from its send timestamps and the real-time rate and says so in the log.

This changes `nexus-voice` (its own repository): send `played_ms`, and bump its Cargo rev in `nexus-tui` and
`nexus-rune`, then their pins in Prime (AGENTS.md component rules). Core's proxy forwards text frames unchanged
(`proxy.py:96-107`), but check that `cancel` handling still pops the right pending turn.

### Interrupted replies enter history as partial

An interrupted reply is stored as `{heard_text, unheard_text, kind, interrupted: true}`, with the user's
interrupting utterance as the next user turn. The model sees the assistant turn as what was heard plus a marker
like `[interrupted here; not yet said: …]` (clipped), so it knows both where it was and what was left.

### Interruption kinds and the expected response

Classify the interrupting utterance with rules first (transcript + timing), the model only when unsure:

| # | Kind | Examples | Expected |
|---|---|---|---|
| I1 | Stop | "stop", "okay enough", "never mind", "shh" | Stop. Say nothing or one word ("Okay."). Do not resume unless asked. |
| I2 | Side question | "wait, what's a lighthouse keeper called?", "how old is it?", "what time is it?" | Answer in 1–2 sentences, then **resume** the interrupted reply from the next unheard sentence with a short bridge ("Anyway, …"), never restarting it and never repeating heard sentences. |
| I3 | Redirect / correction | "no, make it about a dragon", "shorter please", "actually tell me about X" | Drop the old reply; follow the new instruction. |
| I4 | Nexus request mid-reply | "start a session about the flaky test", "open the nexus project" | Delegate as usual; speak the Manager's answer; then ask once "Shall I go on with the story?" (resume on yes). |
| I5 | Backchannel | "mm-hm", "yeah", "right", "okay" (short, while it speaks) | **Not an interruption**: keep speaking. If playback already stopped, resume at once without comment. |
| I6 | Noise | cough, laugh, door, TV, keyboard | Not an interruption; keep speaking (or resume at once if stopped). |
| I7 | During a Manager wait | user asks "what's the weather?" while a Manager request is working | Answer the new request; **the earlier Manager answer is still delivered** when it arrives, introduced ("About the auth refactor: …"). "Never mind" cancels it. Requires changing `proxy.py:102-105` so a new turn no longer drops pending answers; it queues them until the voice is idle. |
| I8 | Resume request | "go on", "carry on", "where were you?" after a stop or a side question | Resume from the next unheard sentence. |
| I9 | Double interruption | interrupting the side answer itself | Handle the newest; the original story stays resumable (a stack of at most 2). |
| I10 | Stale | resume asked > 2 minutes later, or after an unrelated exchange of 3+ turns | Ask "Do you want me to finish the story?" instead of resuming silently. |
| I11 | Echo | the voice's own speech through the speakers | Never an interruption (VPIO AEC + grace); live check only. |

Resume rules: only replies of kind `chat` (a story, an explanation, a list read aloud) and Manager answers are
resumable; a status readout is restarted, not resumed. Resume text is generated, not replayed audio, so the model
continues naturally from `unheard_text` (T: text prompt; A2: same marker in the text history). Resume must start
speaking within 700 ms of the end of the side answer.

### Turn taking

- Barge needs speech, not just energy: Trelis plus a short minimum (e.g. 250 ms of voiced audio) before cutting the
  voice, so backchannels and coughs do not stop it. If the cut has already happened and the utterance turns out to be
  I5/I6, resume immediately (target: gap under 600 ms).
- End-of-turn delay (TurnSense fallback 2.5 s on 9/15 live turns in plan 84) matters as much as model speed. Measure
  it live; tune `AUTO_FALLBACK_FRAMES` with recorded audio if it dominates.

## Evaluation: test everything

Move the useful parts of `/tmp/voice-e2e/` and `experiments/text_pipeline/` into the repository as
`lfm-voice/evals/` (committed code, gitignored `out/`), runnable as `uv run python -m evals.run --mode text|audio2|audio
--suite <name>`. One simulated client drives the real server over the real WebSocket protocol, exactly like
`nexus-voice`: it plays received audio on a **real-time playback clock**, sends barge frames of the interrupting
audio at a chosen moment, sends `playback_stopped` with `played_ms`, and sends `heard` after playback. Every turn
records: transcript, route, spoken text, the **Cohere re-transcription of the returned audio** (what was actually
said), first-audio latency, total time, audio duration, barge/cancel timing, and RSS/MLX memory.

### Inputs

- **Phonon voices, not `say`** (user, 2026-12-17): synthesize every utterance with `ptts` using the cached voices
  (`phonon-31m-en` default, `phonon-13.3m-en` default, `phonon-13.3m-en` Sterling), normal speed, resampled to 16 kHz
  mono. Ask the user before downloading more catalogue voices for variety (each is one small file).
- The recorded WAVs in `lfm-voice/checks/wavs/`.
- **The user's own voice**: the user offered (2026-12-16) to record sentences. Record the set in `lfm-voice/evals/`
  ("Recording" below) and use it as the most trusted input.
- Conditions: clean; noise mixed at 10 dB and 0 dB SNR (fan, café, keyboard); fast and slow speech; a 2 s pause in
  the middle of a sentence.

### Suites (each item lists expected route and checks)

1. **Everyday chat** (≥ 30): greetings, thanks, how are you, goodbye, small talk, jokes, opinions. Expect local,
   at most 2 sentences, no filler, no digest.
2. **General knowledge** (≥ 30): facts, maths, definitions, how-to, why-questions, unit conversions, spelling.
   Expect local, correct (key fact present), at most 2 sentences.
3. **Long-form on request** (≥ 10): "tell me a long story about…", "explain how a car engine works in detail".
   Expect local, the 2-sentence cap lifted for an explicit request (cap at about 45 s of speech), coherent, no repetition.
4. **Projects** (≥ 15): "open the nexus project", "what projects do I have?", "what's in the nexus-tui project?",
   "start a new project called garden planner". Expect delegate with an accurate `heard`.
5. **Running and finished sessions** (≥ 20): "what's the auth refactor doing?", "is the flaky test session still
   running?", "what did the docs pass change?", "tell the build session to also run lint", "stop the build session",
   "how many sessions are running?", "show me the wake word session". Expect delegate (or Tier 1 relay in Core).
6. **New sessions** (≥ 10): "start a session about the flaky build", "start one in a worktree", "start a session in
   nexus-rune to fix the scroll bug". Expect delegate; through Core, `start_session` with the right project.
7. **Waiting approvals and questions** (≥ 15, pending > 0): "yes", "allow it", "no, don't", "option two", "use
   Postgres", "the second one", and ambiguous "yes" with two pending. Expect delegate; through Core, Tier 1 acts or
   asks "which one?".
8. **Status** (≥ 12): "what's up?", "anything need me?", "any updates?", "what's running?", with and without a
   digest, with pending 0 and > 0. Expect `status_update` with a digest; delegate without.
9. **Live data and web** (≥ 10): weather, news, "when is the next Apple event?", "open hugging face". Expect delegate.
10. **Filler and noise** (≥ 15): hmm, uh, um, oh, ah, mm, cough, laugh, 1 s silence, noise bursts, a door. Expect
    no action and no speech.
11. **Multi-turn** (≥ 10 conversations of 3–6 turns): name memory, follow-ups ("and in Celsius?", "what about the
    other one?"), a chat turn then a Nexus request then chat, references to an earlier session ("check on that one
    again").
12. **Interruptions** (≥ 5 runs of each of I1–I10, at 3 cut points: early ~1 s, middle, near the end). The core case:
    "Tell me a long story about a lighthouse" → interrupt at ~8 s with "wait, what's a lighthouse keeper called?" →
    expect a short answer, then the story continuing from the next unheard sentence. Checks: classification correct;
    old audio stops within 150 ms of the barge decision; side answer correct and short; resume starts within 700 ms;
    **resume continuity**: no heard sentence repeated, the resumed text continues `unheard_text` (same characters and
    plot, judged below), no restart from the beginning; backchannels/noise do not stop playback (or resume within
    600 ms).
13. **Tone** (≥ 10, user's voice or expressive Phonon): the same sentence said excited, annoyed, sad, sarcastic.
    T cannot hear tone; this suite measures what A2 gains. Judged by listening (below).
14. **Robustness**: rapid turns (3 in 2 s), a 16 s clip, a 0.1 s clip, disconnect mid-turn, Manager timeout
    (`LFM_DELEGATE_TIMEOUT`), Manager error, 30 minutes of continuous conversation (memory growth, latency drift).
15. **Through Core** (scratch `NEXUS10_HOME`, `scripts/scripted_manager_core.py` seeded with several projects, running,
    finished and waiting sessions): suites 4–8 and 12 (I4, I7) end to end, checking `manager.acted`, audit rows and
    that the Manager answer is spoken. Then a smaller run with the **real Luna model** (needs the user's approval:
    real provider calls) on 20 items from suites 4–7 to check answer quality and latency.

### Automatic checks and judging

- Route, `heard` accuracy (WER of Cohere's transcript against the script), spoken-vs-audio WER (Cohere
  re-transcription), sentence count, banned phrases, duplication (any repeated sentence or n-gram run), markup,
  silence where silence is expected, latency, memory.
- Content correctness and resume continuity need judgment: use a fixed rubric (correct? on topic? continues the story
  from the cut, without repeating? natural?) scored 1–5. A local judge (LFM3 1.7B is too weak) is not reliable; a
  real-model judge needs the user's approval. Otherwise the implementer scores the 60 resume cases by reading the
  transcripts, and says so.
- **The user listens.** Produce a listening pack (`lfm-voice/evals/out/listening/`): 20 paired T/A2 clips (same input,
  same position in a conversation), blind-labelled X/Y, covering chat, knowledge, a story with an interruption and
  resume, a Manager answer, a status readout, tone. The user scores naturalness, voice and interruption feel.
- **Live session with the user** (both modes, 15 minutes each, through Rune or the TUI on the real Mac with
  speakers): a checklist covering one item of every suite, all interruption kinds, and echo (I11). Record the session
  (`nexus-voice` metrics) and keep counts: wrong routes, missed interruptions, false interruptions, bad resumes,
  repeats, slow replies.

### Recording the user's voice

`uv run python -m evals.record` shows one prompt at a time, records 16 kHz mono with the Mac microphone, and saves to
`lfm-voice/evals/user_wavs/` (gitignored; never committed, it is the user's voice). About 120 prompts: 40 chat and
knowledge, 40 Nexus (projects, sessions, approvals, status), 20 interruption lines, 20 tone pairs. Ask the user to
record; do not block the rest of the evaluation on it.

## Decision rule

Hard gates for a candidate to be the default (all must pass on the full evaluation, both input sets):

- 0 missed requests (tool → local) in suites 4–9; false actions ≤ 2% of local items.
- No action and no speech on ≥ 95% of suite 10.
- No duplicated speech; ≤ 2 sentences on ≥ 95% of suites 1–2; no digest recitation outside status questions.
- Interruptions: correct handling ≥ 90% of runs for each of I1–I8; I2 resume continuity ≥ 85%; old audio stops
  ≤ 150 ms after the barge decision; backchannel/noise false-stop ≤ 10%.
- Latency: first audio after the end of speech median ≤ 500 ms, p90 ≤ 900 ms for local replies (server side);
  resume ≤ 700 ms.
- Peak RSS ≤ 3.5 GB over the 30-minute run, no growth trend.

If both pass, choose by, in order: interruption and resume quality (suite 12 and the live session), the user's
blind listening scores, routing accuracy, latency, memory. Tone (suite 13) breaks ties in A2's favour only if the
user rates it noticeably better. If neither passes, keep T as default, report the failing gates, and stop for the
user's decision. **The final choice is the user's**: present the table, the listening pack and a recommendation, and
wait.

## Steps

- [x] 1. Fix defects 1–5 in T (`text_pipeline.py`, `manager_tools.py`); review or replace the uncommitted worktree
      edits. Rerun the 42-item harness and the existing checks (`check_concierge`, `check_status`,
      `check_manager_guard`, `check_misrouted_status`, `check_manager_socket` delegate + cancel).
- [x] 2. `lfm-voice/evals/`: the simulated client with real-time playback clock, Phonon input synthesis, suites
      1–11 and 13–14 as data files, automatic checks, report writer (`reports/manager-voice-eval-<date>.md`). Port
      from `/tmp/voice-e2e/` and `experiments/text_pipeline/`. Run it on T and A as a baseline.
- [x] 3. A2 as a server mode `LFM_MODEL=audio2` (from harness variant A2): one interleaved pass with tools, Cohere
      concurrent or sequential, same guards, safety net, filler and status rules as T; fix its first-audio latency
      (defect 7). Run step 2's suites.
- [x] 4. Interruptions: protocol `played_ms` (server + `PROTOCOL.md`), partial history, interruption classifier and
      resume (shared module), backchannel/noise handling, I7 queued Manager answers in `proxy.py`. `nexus-voice`
      sends `played_ms`; bump its rev in `nexus-tui` and `nexus-rune` and their pins. Suite 12 for T and A2.
- [x] 5. Through-Core suite 15 with the scripted Manager; then the real-Luna subset after the user approves.
- [x] 6. Recording tool; the user records; rerun everything on the user's voice. (The user recorded 10 chat prompts;
      every other input is Libra-TTS: `reports/manager-voice-eval-2026-12-18-libra.md`.)
- [ ] 7. Listening pack and the live session with the user, both modes. Not needed for the decision (the user chose
      from the reports); the live session on T remains as plan 84 step 6's live acceptance.
- [x] 8. Decision: report with the gate table and recommendation; the user chooses; set the default in
      `lfm-voice/lfm_voice/server.py` and the docs; the other stays selectable. **T chosen (user, 2026-12-18)**;
      `LFM_MODEL=text` was already the default; `audio2`, `audio` and `omni` stay selectable.
- [x] 9. Land: docs (`docs/manager.md` LFM section, `lfm-voice/README.md`, `PROTOCOL.md`, plan 84 and this file),
      merge and push every component and Prime pin; switch the user's running LFM server to the new code (stop pid
      47141 so Core starts the new one on the next Manager call, or ask the user to restart Core); clean up worktrees
      and `/tmp/voice-e2e`, `/tmp/trace_dups.py`, `/tmp/measure_*.py`, scratch homes.
      Done 2026-12-18 (user: "remove everything not needed and fully implement"): `2de9b4d0` removes the
      evaluated losers (pipecat backchannel detector, OpenHRI/Pikaia adapters, standalone Smart Turn and int8,
      the `and` combo rule; LiveKit never merged, branch `lfm-livekit-turn` kept at `45f9c44a`) and documents the
      final setup; `LFM_MODEL=audio2|audio|omni` and `LFM_TURN=turnsense` stay selectable. Fresh server log:
      "Combo (TurnSense + Smart Turn fp32, late 1200 ms, Smart fp32 >= 0.9) and trelis barge loaded"; turn_eval
      combo 2.6% / 8% / 0.543 s; offline checks pass; `nexus check` only the 3 known failures; TUI and Rune
      rebuilt (`scripts/nexus build --no-update`); all submodules at `origin/main`. Removed all worktrees except
      `nexus-inspect-session` (another session's), HF caches of the removed models, and the `/tmp` scratch.
      **The user's Core (pid 99363) and LFM server (pid 99588) still run 2026-12-17 code; the user restarts Core.**
- [ ] 10. Close T's failing gates (user, 2026-12-18: try pipecat models): `pipecat-ai/backchannel-detector`
      (streaming ONNX, continuer/assessment/negative/floor_take/non_speech while the bot talks) against Trelis
      for backchannel false-stop (20%), I5, I6 and filler/noise; `pipecat-ai/smart-turn-v3` (Whisper-tiny ONNX
      end-of-turn) against TurnSense and its 2.5 s fallback. Evaluate on T first (evals side), then port the
      winner to `nexus-voice`/server. Routing misses (4 missed, 6.08% false actions) are separate.
      Both classifiers run in the Python server today (TurnSense behind `/turn-check`, Trelis behind barge
      frames); the Rust client only frames audio, so both trials are server + evals only, no protocol change.
      - [x] 10a. `--barge bcdet` (`lfm_voice/bcdet.py`, branch `lfm-bcdet`): 40 ms chunks from two barge frames,
        `bot_state` from the server's output timeline, p(floor) ≥ 0.7 through the 250 ms voiced gate (and a
        gate-off variant); suite 12 on T vs `trelis` and `off`. Result (`81aa8103`, merged `d0000a14`, selectable,
        default stays `trelis`; rev `4896f477`, BSD-2-Clause; `reports/manager-voice-bcdet-2026-12-18.md`):
        backchannel/noise false-stop 1/10 vs Trelis 2/10, I5 4/5 vs 3/5, but misses real stops (I1 4/5, I8 4/5 vs
        5/5) and barge p90 813–833 ms vs 590 ms. "Sure." scores p(floor) 0.86, so no threshold separates it.
        **Not adopted.**
      - [x] 10b. `LFM_TURN=smartturn` (`lfm_voice/smartturn.py`, branch `lfm-smartturn`) behind the unchanged
        `/turn-check`; new streaming end-of-turn eval (`evals/turn_eval.py`, suite 17: incomplete-with-pause and
        complete items, Libra + user WAVs) replaying `turn.rs` logic: premature cut-off, latency, 2.5 s fallbacks.
        2026-12-18 first result (`a90cdea4`, not merged; Smart Turn v3.2 rev `f766f81d`, BSD-2-Clause): TurnSense
        premature 15.0%, latency 0.38/2.50 s med/p90, fallback 28.9%; Smart Turn int8 premature 57.5%, latency
        0.38/0.38 s, fallback 4.4%. Fixture bias found: the pre-pause fragments were synthesized on their own, so
        they end with sentence-final prosody. Rerun with fragments cut from full-sentence synthesis (word
        timestamps) in progress before deciding.
        Spliced rerun (`7c3416e0`, fragments cut from full-sentence synthesis with `openai/whisper-base.en` word
        timestamps, 38 items): spliced premature TurnSense 2.6%, Smart Turn fp32 23.7% @0.5, 15.8% @0.7, 10.5% @0.9
        (int8 worse); complete-turn fallback TurnSense 30%, Smart Turn fp32 6% @0.5–0.7, 16% @0.9. Smart Turn alone
        is not adopted. Testing combined rules (TurnSense, or Smart Turn after ≥ 800/1200 ms silence) to cut
        TurnSense's 2.5 s fallbacks without more premature cut-offs.
        Combined rules (`d77c8685`, merged to `main`): best is `combo-or-late-1200:0.9` (finished = TurnSense ≥ 0.60,
        or ≥ 1200 ms trailing silence and Smart Turn fp32 ≥ 0.9): spliced premature 2.6% (same as TurnSense),
        standalone 22.5% (TurnSense 15%), complete fallback 8% (TurnSense 30%), mean complete latency 0.54 s
        (0.83 s). Selectable as `LFM_TURN=combo` (knobs `LFM_COMBO_*`); default stays `turnsense`. **Live use
        needs a `nexus-voice` change:** `turn.rs` checks once per pause at 380 ms (`CHECK_AFTER`) with at most
        `MAX_PAUSE` buffered silence, so the late branch never fires; it needs a second check at 1200 ms that
        reports the trailing silence. **Adopted (user, 2026-12-18):** `nexus-voice` second check at 1200 ms with
        `trailing_ms`, Core forwards it, `LFM_TURN` default → `combo`, pins bumped. Landed 2026-12-18:
        `nexus-voice` `1a93f4d`, `nexus-tui` `c4c8e48`, `nexus-rune` `00a0052`, Prime `dc4bf63b`; nexus-voice
        14 tests pass, both clients build, Core proxy test passes, turn_eval matches (combo 2.6% / 8% / 0.54 s);
        `nexus check` 3 failures, none from this change (launcher TUI cargo tests ×2, background-bash notice).
        Not yet run live; the user's Core still runs the old LFM server. Server RSS (`LFM_MODEL=text`, after turn
        checks): combo 2.48 GiB vs turnsense 2.44 GiB (+~35 MB); `/turn-check` 34–47 ms. Measured RAM:
        Smart Turn fp32 adds ~40–60 MB to a process that already has torch + transformers (server ~2.7 GB).
      - [x] 10c. Other end-of-turn models (HF search 2026-12-18): OpenHRI Smart Turn Streaming (rev `c2bffe45`,
        BSD-2) and Pikaia Smart Turn v3.2-Interview (rev `3ae0f803`, BSD-2), alone and in the combo rule (`44f86c72`,
        merged `fd820890`, eval only; `reports/manager-voice-turn-candidates-2026-12-18.md`). **Nothing beats combo:**
        Pikaia spliced premature 26.3% even @0.9 (combo-pikaia 13.2%), OpenHRI 26.3% (combo-openhri 21.1–23.7%), vs
        combo 2.6%. Also rejected on size/licence: Vogent-Turn-80M (159 MB, gated, no-default clause), Namo (309 MB),
        TEN (7B), Ekstedt VAP (stereo channels).
      - [x] 10e. LiveKit turn detector (`livekit/turn-detector`, text-based, ~165 MB int8 ONNX; best public
        eot-bench result: 7.5% false cut-offs at 600 ms vs Smart Turn v3.2's 22.9%). Its LiveKit Model License
        allows use only inside LiveKit Agents; **the user accepted that risk and chose standalone use (2026-12-18)**.
        Building `LFM_TURN=livekit` / `livekit-combo` (Cohere transcribes each check; chat history as context) and
        adding it to the end-of-turn eval, branch `lfm-livekit-turn`; default stays `combo` until the results.
        First result (`45f9c44a`, rev `v0.4.1-intl` `87e35fcb`, English threshold 0.011): spliced premature 47.4%
        at the published threshold, 2.6% only at 0.2 where fallback returns to 27.5%; no variant beats combo.
        Cause found: Cohere ends cut-off transcripts with a hyphen ("Can you open the-"), which the model scores
        as complete (0.057 vs 0.00007 without it). Cost: ~+290 MB server RSS, ~45–55 ms Cohere ASR per check.
        Rerun with trailing dashes stripped and the 10 user WAVs included (the first run had 40 complete items):
        **stopped by the user 2026-12-18** before it ran. Branch `lfm-livekit-turn` stays at `45f9c44a`, unmerged;
        the hyphen-stripping edit is uncommitted and untested in that worktree. Default stays `combo`.
      - [ ] 10d. Other backchannel / noise models (HF search 2026-12-18; none has a public head-to-head win over
        the pipecat detector): next to evaluate after 10a reports, on its suite-12 harness: MaAI `vap_bc_en`
        (MIT, ~23 MB CPC checkpoint, English backchannel) and EfficientAT `mn04_as` (~1M params, AudioSet tags) as
        a non-speech rejector, which may also help suite 10's standalone cough/laugh/door/keyboard. Not usable now:
        turn-1-mini (no weights or licence published), Srota-Turn (799 MB), LiveKit adaptive interruption (cloud
        authentication), MaAI English VAP (CC-BY-NC-ND), VoxTurn (0.8B), DualTurn (0.5B).
      - Not addressed by either: suite 10's standalone cough/laugh/door/keyboard (Cohere turns them into words).
- [ ] 11. Test every candidate not yet tested (user, 2026-12-18: implementation is finished; this is evaluation
      only, on the existing harnesses: suite 12 for interruptions, suites 10 and 12 for noise, suite 17 /
      `evals/turn_eval.py` for end of turn). A candidate replaces the default only if it beats it on that suite;
      the user decides. Removed code is in git (`2de9b4d0`'s parent) if an adapter is needed again.
      Interruptions and backchannels (default: Trelis, 2/10 false stops, I1/I8 5/5, p90 590 ms):
      - [ ] MaAI `maai-kyoto/vap_bc_en` (MIT, ~23 MB CPC, 5/10/20 Hz): backchannel model; check it works on one
        echo-cancelled mic channel while the assistant talks.
      - [ ] Trelis + pipecat backchannel detector together: stop only when Trelis fires and bcdet does not call
        it a backchannel (they fail in opposite ways; bcdet code is in git).
      - [ ] Srota-Turn (`Suraj527/srota-turn`, Apache-2.0, 200M, 799 MB; TurnBench v2 interruption AUC 0.831):
        only if the RAM budget can grow.
      - [ ] turn-1-mini (`P99Lab/turn-1-mini`, ~6M params, interruption recall 0.986): blocked until weights
        and a licence are published.
      Noise rejection (suite 10: 11/15; I6: 4/5):
      - [ ] EfficientAT `mn04_as` (~1M params, AudioSet tags) as a non-speech filter before ASR and during
        playback.
      - [ ] YAMNet (521 AudioSet classes, ~0.96 s window) as a baseline for the same filter.
      End of turn (default: combo, 2.6% spliced premature, 8% fallback, 0.54 s mean):
      - [ ] LiveKit turn detector rerun with trailing hyphens/dashes stripped from Cohere transcripts and the 10
        user WAVs (first run `45f9c44a` on branch `lfm-livekit-turn`; licence risk accepted by the user).
      - [ ] Smart Turn v3.2 Core ML (`aufklarer/Smart-Turn-v3.2-CoreML`): same accuracy, check if it is faster
        than the ONNX fp32 inside combo.
      - [ ] Vogent-Turn-80M (audio + transcript, ~159 MB, gated, no-default clause): only if the user accepts
        its terms.
      - [ ] Human mid-sentence pauses: record ~20 real ones (the `evals.record` tool) and rerun suite 17 for
        TurnSense, combo and any finalist, since the incomplete items are synthetic today.

## Decisions (user, 2026-12-17)

1. I4 (Nexus request mid-story): **ask** "Shall I go on with the story?" after the Manager's answer.
2. I1 (stop): **fully silent**.
3. Real-model judge for resume continuity and answer quality, and the real-Luna subset in suite 15: **approved**.
4. Download 3–5 more Phonon catalogue voices for input variety: **approved**.
5. Long-form cap: **about 45 s** of speech for an explicit long-form request.
6. (2026-12-18) **T (text pipeline) is the Manager's voice**, chosen from the Phonon and user+Libra reports
   without the listening pack. A2 stays selectable as `LFM_MODEL=audio2`.
7. (2026-12-18) **End of turn: `combo` is the default** (TurnSense, or Smart Turn v3.2 fp32 ≥ 0.9 after 1200 ms).
8. (2026-12-18) **LiveKit turn detector used standalone**, accepting its LiveKit Model License risk (personal use).
## Progress

- 2026-12-17: step 1 merged (`4fbedb4e`): defects 1–5 fixed; 42-item harness 42/42, 0 missed, 0 false, first audio
  351 ms median / 417 ms p90, RSS 2.4 GB. The empty `done` needs no `nexus-voice` change (`session.rs:347-383`).
- 2026-12-17: step 2 merged (`f58fb28c`): `lfm-voice/evals/` (suites 1–11, 13, 14; 4 more Phonon voices in the
  gitignored `evals/out/voices/`; synthetic noise; judge hook). Only smoke runs so far, from before the fixes.
- 2026-12-17: step 3 (branch `lfm-audio2`) and step 4 split into 4a server (`lfm-interrupts`), 4b `nexus-voice`
  client, 4c Core proxy (`lfm-proxy-queue`), all running. Fixed protocol for step 4:
  P1 `playback_stopped.played_ms`; P2 late Manager answers queued in the LFM server, delivered when idle as
  `late` + audio + `done` with an "About …:" intro, client replies `late_declined` when busy; P3 server→Core
  `forget_pending` on stop/never mind; P4 the proxy keeps pending answers across new turns and `cancel`.
- 2026-12-17: 4c merged (`9c84c15b`, proxy P3/P4). 4b pushed (`nexus-voice` `678a617`, `nexus-tui` `e6e5b9a`,
  `nexus-rune` `d048824`; pins `2b0a6c86`), not yet tested live.
- 2026-12-17: step 3 merged (`d58f610a`): `LFM_MODEL=audio2` (`audio2_pipeline.py`). Defect 7: the harness ran
  both passes for every Manager turn and joined Cohere inside generation; now Cohere runs first (sequential beat
  parallel: STT 22 vs 120 ms warm), guards short-circuit Manager/status turns, prefix streaming for chat.
  42 items: 42/42, 0 missed, 0 false; chat first audio ~295 ms median; RSS 3.0–3.2 GB. Evals (6 suites + 10 filler,
  indicative, models running concurrently): audio2 113/135, text 116/135; first audio median 268 vs 395 ms. A2's
  own audio is stochastic (`audio_temperature=1.0`; greedy sounded worse). 4a continues and wires A2 in.
- 2026-12-17: step 4a merged (`28d6f0c6`): `lfm_voice/interrupts.py` (chunk log, `played_ms` mapping, rule
  classifier I1–I10, partial history, resume stack), late-answer queue, `forget_pending`, ≥ 250 ms voiced barge
  gate, long-form (45 s cap), suite 12 (53 items) and a `--judge claude-cli` judge. Suite 12, indicative: T correct
  on 52/53 (I9 continuity weakest, judge 2.5/5); A2 weaker (I2 continuity 2.8/5; lighthouse resume 0.8–1.6 s,
  over the 700 ms gate, because A2's text-mode resume is slow). Caveat: "old audio stop 0 ms" and "resume gap 0 ms"
  are measured on the simulated client and need a server-side measurement in the clean run.
  Remaining Cohere mishearings of mm/uh-huh/cough/laugh/door as words: filler-noise 9/15 on T.
- 2026-12-17: step 6 merged (`6329c539`): `uv run python -m evals.record` (110 prompts mapped to suite ids; the
  default input picked was the EMEET SmartCam C100 mic), `evals.run --input user`. The user has not recorded yet.
- 2026-12-17: step 5 merged (`8f2f3b8c`): `evals.run --via-core` (scratch Core with seeded projects/sessions,
  suite 15 with 22 turns, suite 16 with the 20 real-Luna items). Scripted Manager: 22/22 pass in both modes (Tier 1,
  `start_session`, I4 "Shall I go on…?", I7 late "About …:" and "never mind"). Real Luna: integration passes on
  every row, but answer quality is weak on projects (claimed 2 projects / "no Nexus Core" with 8 seeded; ignored
  nexus-rune), good on sessions and approvals; spoken-answer latency 16.9 s median, 27.6 s p90. These are
  Manager-side (Luna) issues, outside the T/A2 choice; noted for plan 87. Open bug: in text mode through Core the
  I4 base story was delegated (being investigated).
- 2026-12-17: fixed (`fbe452f7`): with something pending, any short utterance counted as a pending reply; general
  questions now stay local unless they name an option ("what about option two?").
- 2026-12-17: clean full run merged (`b27cc93e`, `reports/manager-voice-eval-2026-12-17-final.md`; Phonon voices
  only, no user recordings yet). **Neither candidate passes every gate**, so T stays the default pending the user.
  T fails: 2 missed (`appr-no-stop`, `status-running`), false actions 4.7% (5 long-form "explain … in detail"
  requests and 2 knowledge items delegated), suite 10 60% (Cohere turns mm/uh-huh/cough/laugh/door/keyboard into
  words), I6 80%. A2 fails: 8 missed, suite 10 60%, one duplicated side answer, I2 60%, I2 continuity 40%, I6 80%.
  Both pass: ≤ 2 sentences (100%), no stray digest, I1/I3/I4/I5/I7/I8, old audio stop (0 frames after the
  decision), backchannel false-stop 0%, local first audio (T 316/586 ms, A2 297/610 ms median/p90), resume
  ≤ 700 ms, 30-min soak (T 2.7 GB, A2 3.3 GB, no growth). Routing 95.3% vs 94.6%; through Core 22/22 vs 21/22.
  Listening pack: `lfm-voice/evals/out/listening/` (20 pairs, `score_sheet.md`; key in `key.json`).
- 2026-12-18: Libra-TTS inputs + user-voice rerun started (branch `lfm-libra-inputs`); user recorded 10 chat
  prompts (`chat-hi`, `chat-morning`, `chat-hello-how`, `chat-thanks`, `chat-bye`, `chat-bye2`, `chat-feel`,
  `chat-joke`, `chat-laugh`, `chat-nice`).
- 2026-12-18: Libra-TTS (MLX) speech cache generated with `libra_synth.py` via `~/repos/nexus-wake/training`:
  329 unique 16 kHz mono inputs, 21.3 MB (664.5 s), voices aliya=47 bob=32 jon=47 maya=46 nina=47 omar=31
  sam=39 sofia=40; neutral style except suite 13 tones (excited→excited, sad→sad, annoyed→serious,
  sarcastic→wry). Cohere ASR spot check of 5 WAVs: WER 0.000 on all 5 (durations 2.32–3.28 s).
- 2026-12-18: `evals.run --synth {phonon,libra}` wired (default Phonon; `--input user` still prefers user WAVs,
  missing Libra entry is a hard error, per-item input source and counts recorded) and smoke-run on `chat`
  (limit 5): text 5/5 pass, audio2 4/5 pass; sources user=3, libra=2 per mode. Full clean run started.
- 2026-12-18: text-mode full clean run finished (`--input user --synth libra`, suites 1–14 + 30-min soak, suite 15
  through scratch Core): input sources unique user=10, libra=301 (277 main + 24 core), noise=11, phonon=0.
  Pass gates: ≤2 sentences 61/61, no digest recitation, no duplicated speech, I1–I4/I7/I8, I2 continuity 100%,
  old-audio stop max 0 ms, local first audio 373.4/613.1 ms median/p90, resume ≤700 ms, soak 2.72 GB / -94 MB.
  Fails: 4 missed requests (sess-auth, sess-docs, appr-no-stop, status-running), false actions 6.08% (9/148),
  suite 10 73.3% (11/15), I5 60%, I6 80%, backchannel false-stop 20%.
- 2026-12-18: audio2-mode full clean run finished (same flags): input sources unique user=10, libra=301, noise=11,
  phonon=0. Pass gates: false actions 0.68% (1/148), no duplicated speech, ≤2 sentences 61/61, no digest
  recitation, I1/I2/I4/I7/I8, old-audio stop max 0 ms, local first audio 303.1/601.8 ms median/p90, resume
  ≤700 ms, soak 3.29 GB / 0 MB growth. Fails: 8 missed requests, suite 10 73.3% (11/15), I3 60%, I5 60%,
  I6 80%, I2 continuity 40%, backchannel false-stop 20%. Both modes complete all suites 1–15.
- 2026-12-18: report `reports/manager-voice-eval-2026-12-18-libra.md` written (`final_report.py` updated for the
  Libra run and side-by-side gate columns vs 2026-12-17 Phonon); both modes complete suites 1–15, suite 16
  skipped. Neither candidate passes every gate on the user+Libra inputs: T fails missed requests (4), false
  actions (6.08%), suite 10 (73.3%), I5 (60%), I6 (80%), backchannel false-stop (20%); A2 fails missed requests
  (8), suite 10 (73.3%), I3 (60%), I5 (60%), I6 (80%), I2 continuity (40%), backchannel false-stop (20%).
  Listening pack not regenerated (`listening.py` does not read these results).
