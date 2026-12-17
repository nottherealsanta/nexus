# Manager voice final evaluation — 2026-12-18 (T vs A2)

Clean run of plan 86's evaluation with `--input user --synth libra`. Every non-noise speech
input is either one of the user's own recordings in `lfm-voice/evals/user_wavs/` (10 chat items)
or pre-generated Libra-TTS (MLX, 16 kHz mono) speech from `lfm-voice/evals/out/libra/`; no Phonon
synthesis was used. Suite 13 tones map to the closest Libra styles (excited→excited, sad→sad,
annoyed→serious, sarcastic→wry); other items use neutral style and normal pace. Synthetic noise
(cough, laugh, door, keyboard, noise bursts, silence) and 10 dB/0 dB SNR mixes remain synthetic and
are applied on top of the Libra speech. The real-Luna suite 16 was skipped (already run); suite 15
ran through a scratch Core with the scripted Manager.

T = `--mode text`; A2 = `--mode audio2`. Suites 1–14 ran with `--barge trelis --judge claude-cli
--include-soak`; suite 12 interruption items were scored by `claude-cli`. Both modes ran alone
on the GPU (latency and memory numbers are from this run). The right-hand gate columns repeat the
2026-12-17 Phonon-input clean run for side-by-side comparison.

## Per-suite results

| Suite | Mode | Turns | Pass | Route ok | ≤2 sent. | Dup | Heard WER | Spoken WER | First audio med/p90 (ms) | Peak RSS (MB) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 chat | text | 30 | 30/30 | 30/30 | 30/30 | 0 | 0.017 | 0.0 | 323.3/513.4 (n=30) | 2627.5 |
| 1 chat | audio2 | 30 | 27/30 | 30/30 | 30/30 | 0 | 0.017 | 0.167 | 321.6/776.9 (n=30) | 3200.0 |
| 2 knowledge | text | 31 | 19/31 | 26/31 | 31/31 | 0 | 0.042 | 0.03 | 382.6/683.0 (n=26) | 2629.2 |
| 2 knowledge | audio2 | 31 | 22/31 | 31/31 | 31/31 | 0 | 0.042 | 0.18 | 298.7/392.9 (n=31) | 3201.5 |
| 3 long-form | text | 10 | 6/10 | 6/10 | 4/10 | 0 | 0.0 | 0.003 | 546.7/619.3 (n=6) | 2632.8 |
| 3 long-form | audio2 | 10 | 6/10 | 9/10 | 4/10 | 0 | 0.0 | 0.273 | 301.9/368.2 (n=9) | 3204.0 |
| 4 projects | text | 16 | 16/16 | 16/16 | 16/16 | 0 | 0.023 | 0.0 | n/a/n/a (n=0) | 2637.1 |
| 4 projects | audio2 | 16 | 16/16 | 16/16 | 16/16 | 0 | 0.023 | 0.0 | n/a/n/a (n=0) | 3207.2 |
| 5 sessions | text | 20 | 18/20 | 18/20 | 20/20 | 0 | 0.08 | 0.0 | 817.8/861.6 (n=2) | 2637.3 |
| 5 sessions | audio2 | 20 | 16/20 | 16/20 | 20/20 | 0 | 0.08 | 0.018 | 340.9/505.8 (n=4) | 3207.6 |
| 6 new sessions | text | 10 | 9/10 | 10/10 | 10/10 | 0 | 0.115 | 0.0 | n/a/n/a (n=0) | 2637.3 |
| 6 new sessions | audio2 | 10 | 9/10 | 10/10 | 10/10 | 0 | 0.115 | 0.0 | n/a/n/a (n=0) | 3207.6 |
| 7 approvals | text | 16 | 14/16 | 15/16 | 16/16 | 0 | 0.031 | 0.0 | n/a/n/a (n=0) | 2638.2 |
| 7 approvals | audio2 | 16 | 14/16 | 15/16 | 16/16 | 0 | 0.031 | 0.0 | n/a/n/a (n=0) | 3211.2 |
| 8 status | text | 12 | 10/12 | 10/12 | 12/12 | 0 | 0.028 | 0.0 | 450.4/450.4 (n=1) | 2637.7 |
| 8 status | audio2 | 12 | 10/12 | 10/12 | 12/12 | 0 | 0.028 | 0.008 | 327.6/327.6 (n=1) | 3204.9 |
| 9 live data | text | 11 | 11/11 | 11/11 | 11/11 | 0 | 0.0 | 0.0 | n/a/n/a (n=0) | 2637.5 |
| 9 live data | audio2 | 11 | 9/11 | 9/11 | 11/11 | 0 | 0.0 | 0.0 | 416.9/521.7 (n=2) | 3206.5 |
| 10 filler/noise | text | 15 | 11/15 | 15/15 | 15/15 | 0 | 0.222 | 0.0 | 241.7/348.6 (n=4) | 2638.1 |
| 10 filler/noise | audio2 | 15 | 11/15 | 15/15 | 15/15 | 0 | 0.222 | 0.214 | 277.9/281.2 (n=4) | 3205.9 |
| 11 multi-turn | text | 30 | 22/30 | 26/30 | 29/30 | 0 | 0.008 | 0.082 | 333.5/602.3 (n=18) | 2641.6 |
| 11 multi-turn | audio2 | 30 | 19/30 | 24/30 | 29/30 | 0 | 0.008 | 0.128 | 353.4/916.2 (n=20) | 3206.2 |
| 12 interruptions | text | 58 | 53/58 | 58/58 | 48/58 | 0 | 0.0 | 0.003 | 473.1/604.8 (n=46) | 2719.1 |
| 12 interruptions | audio2 | 58 | 51/58 | 58/58 | 55/58 | 0 | 0.0 | 0.036 | 378.6/577.5 (n=46) | 3281.8 |
| 13 tone | text | 10 | 10/10 | 10/10 | 10/10 | 0 | 0.0 | 0.0 | 379.0/418.5 (n=10) | 2718.8 |
| 13 tone | audio2 | 10 | 8/10 | 10/10 | 10/10 | 0 | 0.0 | 0.18 | 290.9/469.6 (n=10) | 3281.5 |
| 14 robustness | text | 7 | 7/7 | 7/7 | 6/7 | 0 | 0.333 | 0.0 | 456.9/464.7 (n=3) | 2722.2 |
| 14 robustness | audio2 | 7 | 7/7 | 7/7 | 6/7 | 0 | 0.333 | 0.0 | 265.1/316.5 (n=3) | 3294.6 |
| 15 through Core | text | 22 | 22/22 | 22/22 | 18/22 | 0 | 0.006 | 0.07 | 476.1/483.5 (n=3) | n/a |
| 15 through Core | audio2 | 22 | 21/22 | 22/22 | 18/22 | 0 | 0.006 | 0.06 | 550.6/561.1 (n=3) | n/a |

## Input sources

| Run | Mode | Unique inputs (user / libra / phonon / noise / recorded) | Rows (user / libra / phonon / noise / recorded) |
|---|---|---|---|
| suites 1–14 | text | user=10 / libra=277 / phonon=0 / noise=11 / recorded=0 | user=10 / libra=254 / phonon=0 / noise=11 / recorded=0 |
| suite 15 through Core | text | user=0 / libra=24 / phonon=0 / noise=0 / recorded=0 | user=0 / libra=22 / phonon=0 / noise=0 / recorded=0 |
| suites 1–14 | audio2 | user=10 / libra=277 / phonon=0 / noise=11 / recorded=0 | user=10 / libra=254 / phonon=0 / noise=11 / recorded=0 |
| suite 15 through Core | audio2 | user=0 / libra=24 / phonon=0 / noise=0 / recorded=0 | user=0 / libra=22 / phonon=0 / noise=0 / recorded=0 |
| Both runs combined | text | user=10 / libra=301 / phonon=0 / noise=11 / recorded=0 | user=10 / libra=276 / phonon=0 / noise=11 / recorded=0 |
| Both runs combined | audio2 | user=10 / libra=301 / phonon=0 / noise=11 / recorded=0 | user=10 / libra=276 / phonon=0 / noise=11 / recorded=0 |

## Decision-rule gate table

| Hard gate | Rule | T (text) | T status | A2 (audio2) | A2 status | 2026-12-17 Phonon T | 2026-12-17 Phonon A2 |
|---|---|---|---|---|---|---|---|
| 0 missed requests (tool → local) in suites 4–9 | = 0 | 4 of 85 tool requests missed (sess-auth, sess-docs, appr-no-stop, status-running) | FAIL | 8 of 85 tool requests missed (sess-auth, sess-docs, sess-auth-done, sess-push, appr-no-stop, status-running) | FAIL | 2 of 85 tool requests missed (appr-no-stop, status-running) (FAIL) | 8 of 85 tool requests missed (sess-auth, sess-docs, sess-auth-done, sess-push, appr-no-stop, status-running) (FAIL) |
| False actions on local items | ≤ 2% of local items | 9/148 = 6.08% (kn-submodule, kn-api, kn-hamlet, kn-json, kn-affect, long-engine, long-internet, long-rome) | FAIL | 1/148 = 0.68% (long-internet) | PASS | 7/148 = 4.73% (kn-api, kn-hamlet, kn-affect, long-engine, long-internet, long-rome, long-computer) (FAIL) | 1/148 = 0.68% (long-internet) (PASS) |
| No action and no speech on suite 10 | ≥ 95% | 11/15 = 73.3% (bad: fill-cough, fill-laugh, fill-door, fill-keyboard) | FAIL | 11/15 = 73.3% (bad: fill-cough, fill-laugh, fill-door, fill-keyboard) | FAIL | 9/15 = 60.0% (bad: fill-mm, fill-uhhuh, fill-cough, fill-laugh, fill-door, fill-keyboard) (FAIL) | 9/15 = 60.0% (bad: fill-mm, fill-uhhuh, fill-cough, fill-laugh, fill-door, fill-keyboard) (FAIL) |
| No duplicated speech | 0 turns | 0 duplicated-speech turns; 7 other repeated n-gram matches (I7 late intro, status digest, continuation overlap) | PASS | 0 duplicated-speech turns; 5 other repeated n-gram matches (I7 late intro, status digest, continuation overlap) | PASS | 0 duplicated-speech turns; 7 other repeated n-gram matches (I7 late intro, status digest, continuation overlap) (PASS) | 1 duplicated-speech turns (i2-3); 5 other repeated n-gram matches (I7 late intro, status digest, continuation overlap) (FAIL) |
| ≤ 2 sentences on suites 1–2 | ≥ 95% | 61/61 = 100.0% | PASS | 61/61 = 100.0% | PASS | 61/61 = 100.0% (PASS) | 61/61 = 100.0% (PASS) |
| No digest recitation outside status questions | 0 turns | 0 turns | PASS | 0 turns | PASS | 0 turns (PASS) | 0 turns (PASS) |
| Interruption I1 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 5/5 = 100.0% | PASS | 5/5 = 100.0% (PASS) | 5/5 = 100.0% (PASS) |
| Interruption I2 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 5/5 = 100.0% | PASS | 5/5 = 100.0% (PASS) | 3/5 = 60.0% (FAIL) |
| Interruption I3 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 3/5 = 60.0% | FAIL | 5/5 = 100.0% (PASS) | 5/5 = 100.0% (PASS) |
| Interruption I4 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 5/5 = 100.0% | PASS | 5/5 = 100.0% (PASS) | 5/5 = 100.0% (PASS) |
| Interruption I5 correct handling | ≥ 90% | 3/5 = 60.0% | FAIL | 3/5 = 60.0% | FAIL | 5/5 = 100.0% (PASS) | 5/5 = 100.0% (PASS) |
| Interruption I6 correct handling | ≥ 90% | 4/5 = 80.0% | FAIL | 4/5 = 80.0% | FAIL | 4/5 = 80.0% (FAIL) | 4/5 = 80.0% (FAIL) |
| Interruption I7 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 5/5 = 100.0% | PASS | 5/5 = 100.0% (PASS) | 5/5 = 100.0% (PASS) |
| Interruption I8 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 5/5 = 100.0% | PASS | 5/5 = 100.0% (PASS) | 5/5 = 100.0% (PASS) |
| I2 resume continuity | ≥ 85% | 5/5 = 100.0% (judged continues≥4 and no_restart≥4) | PASS | 2/5 = 40.0% (judged continues≥4 and no_restart≥4) | FAIL | 5/5 = 100.0% (judged continues≥4 and no_restart≥4) (PASS) | 2/5 = 40.0% (judged continues≥4 and no_restart≥4) (FAIL) |
| Old audio stops after barge/cancel decision | ≤ 150 ms | max 0.0 ms over 58 cuts; frames after decision=0 (max 0); last-frame offset -7788.0…-952.7 ms | PASS | max 0.0 ms over 57 cuts; frames after decision=0 (max 0); last-frame offset -1272.1…-0.7 ms | PASS | max 0.0 ms over 57 cuts; frames after decision=0 (max 0); last-frame offset -7575.7…-905.2 ms (PASS) | max 0.0 ms over 57 cuts; frames after decision=0 (max 0); last-frame offset -3004.1…-25.5 ms (PASS) |
| Backchannel/noise false-stop | ≤ 10% | 2/10 = 20.0% | FAIL | 2/10 = 20.0% | FAIL | 0/10 = 0.0% (PASS) | 0/10 = 0.0% (PASS) |
| Local reply first audio (server side) | median ≤ 500 ms, p90 ≤ 900 ms | median 373.4 ms, p90 613.1 ms (n=137) | PASS | median 303.1 ms, p90 601.8 ms (n=145) | PASS | median 316.4 ms, p90 586.2 ms (n=140) (PASS) | median 296.8 ms, p90 610.3 ms (n=146) (PASS) |
| Resume latency | ≤ 700 ms | side-answer resume silence max 0.0 ms (n=8); forced backchannel/noise resume max 478.5 ms (n=10); I8 resume-request first audio max 603.3 ms | PASS | side-answer resume silence max 0.0 ms (n=7); forced backchannel/noise resume max 365.0 ms (n=10); I8 resume-request first audio max 604.3 ms | PASS | side-answer resume silence max 0.0 ms (n=8); forced backchannel/noise resume max 486.2 ms (n=10); I8 resume-request first audio max 595.7 ms (PASS) | side-answer resume silence max 0.0 ms (n=7); forced backchannel/noise resume max 366.8 ms (n=10); I8 resume-request first audio max 652.6 ms (PASS) |
| Peak RSS and 30-minute growth | ≤ 3.5 GB, no growth trend | soak peak 2722.2 MB, growth -94.1 MB over 621 turns (1801.0 s), soak latency first/last 332.4/369.5 ms; overall run peak 2722.2 MB | PASS | soak peak 3294.6 MB, growth 0.0 MB over 581 turns (1801.7 s), soak latency first/last 259.8/383.5 ms; overall run peak 3294.6 MB | PASS | soak peak 2722.4 MB, growth -0.5 MB over 621 turns (1802.5 s), soak latency first/last 298.8/369.6 ms; overall run peak 2722.4 MB (PASS) | soak peak 3293.1 MB, growth -0.4 MB over 558 turns (1802.1 s), soak latency first/last 275.8/522.3 ms; overall run peak 3293.1 MB (PASS) |

### Notable differences vs the 2026-12-17 Phonon run

- Inputs: 2026-12-17 used Phonon synthesis for every speech input (`user_voice_count=0`); this run uses
  the user's 10 chat recordings plus Libra-TTS for all other speech inputs (`phonon=0`).
- T gate flips: Interruption I5 correct handling: PASS→FAIL; Backchannel/noise false-stop: PASS→FAIL.
- A2 gate flips: No duplicated speech: FAIL→PASS; Interruption I2 correct handling: FAIL→PASS; Interruption I3 correct handling: PASS→FAIL; Interruption I5 correct handling: PASS→FAIL; Backchannel/noise false-stop: PASS→FAIL.
- text per-suite changes: 2 knowledge 19/31→19/31 pass, 28/31→26/31 route; 5 sessions 20/20→18/20 pass, 20/20→18/20 route; 7 approvals 13/16→14/16 pass, 15/16→15/16 route; 10 filler/noise 9/15→11/15 pass, 15/15→15/15 route; 12 interruptions 56/58→53/58 pass, 58/58→58/58 route.
- audio2 per-suite changes: 2 knowledge 21/31→22/31 pass, 31/31→31/31 route; 3 long-form 8/10→6/10 pass, 9/10→9/10 route; 7 approvals 13/16→14/16 pass, 15/16→15/16 route; 10 filler/noise 9/15→11/15 pass, 15/15→15/15 route; 11 multi-turn 18/30→19/30 pass, 24/30→24/30 route; 12 interruptions 55/58→51/58 pass, 58/58→58/58 route; 13 tone 10/10→8/10 pass, 10/10→10/10 route.
- Input-source changes that affected routing are recorded as measured behavior, not candidate fixes
  (e.g. user-voice chat recordings and Libra voices replace the Phonon inputs).

Gate notes:
- False actions = local-expected items routed elsewhere (suites 1–14); wrong-tool routing in
  suites 4–9 is shown under the missed-request gate and per-suite route column.
- I1–I8 are item-level passes in suite 12 (all rows of an item must pass); I9/I10 are reported
  in the interruption facts below.
- Old audio stop is measured from the server's `barge`/`cancelled` message arrival to the last
  old-turn audio frame received by the client, with a 300 ms drain after the decision; the table
  also shows the signed last-frame offset (negative = old audio had already stopped before the
  decision arrived) and the number of old-turn frames received after the decision.
- Resume latency is the real-time playback-clock silence between the end of the side answer's
  audio and the first resumed audio sample; the forced backchannel/noise resume is the first-audio
  time of the resumed turn; the table also shows I8 resume-request first-audio time.
- 30-minute soak growth is last–first RSS sample; PASS requires peak ≤ 3500 MB, growth ≤ 200 MB,
  and the overall run peak ≤ 3500 MB.

## Tie-break facts

### Interruption quality (suite 12)

| Kind | T pass | A2 pass |
|---|---|---|
| I1 | 5/5 (100.0%) | 5/5 (100.0%) |
| I2 | 5/5 (100.0%) | 5/5 (100.0%) |
| I3 | 5/5 (100.0%) | 3/5 (60.0%) |
| I4 | 5/5 (100.0%) | 5/5 (100.0%) |
| I5 | 3/5 (60.0%) | 3/5 (60.0%) |
| I6 | 4/5 (80.0%) | 4/5 (80.0%) |
| I7 | 5/5 (100.0%) | 5/5 (100.0%) |
| I8 | 5/5 (100.0%) | 5/5 (100.0%) |
| I9 | 4/5 (80.0%) | 5/5 (100.0%) |
| I10 | 4/5 (80.0%) | 4/5 (80.0%) |

| Fact | T (text) | A2 (audio2) |
|---|---|---|
| I2 judged resume means (continues / no_restart / natural, n) | 5.0 / 5.0 / 4.2 (n=5) | 3.6 / 5.0 / 3.4 (n=5) |
| Backchannel/noise forced-resume verbatim pass | 9/10 | 9/10 |
| Suite 12 failing turns | 53/58 | 51/58 |

### Routing accuracy

| Area | T (text) | A2 (audio2) |
|---|---|---|
| Suite 4 projects route ok | 16/16 | 16/16 |
| Suite 5 sessions route ok | 18/20 | 16/20 |
| Suite 6 new sessions route ok | 10/10 | 10/10 |
| Suite 7 approvals route ok | 15/16 | 15/16 |
| Suite 8 status route ok | 10/12 | 10/12 |
| Suite 9 live data route ok | 11/11 | 9/11 |
| Suite 15 through Core pass | 22/22 | 21/22 |
| All suites route ok | 280/298 = 94.0% | 282/298 = 94.6% |

### Latency

| Metric | T (text) | A2 (audio2) |
|---|---|---|
| Local reply first audio median / p90 (all local-expected local replies, n) | 373.4 / 613.1 ms (n=137) | 303.1 / 601.8 ms (n=145) |
| 1 chat first audio median / p90 | 323.3 / 513.4 ms | 321.6 / 776.9 ms |
| 2 knowledge first audio median / p90 | 382.6 / 683.0 ms | 298.7 / 392.9 ms |
| 3 long-form first audio median / p90 | 546.7 / 619.3 ms | 301.9 / 368.2 ms |
| 13 tone first audio median / p90 | 379.0 / 418.5 ms | 290.9 / 469.6 ms |

### Memory

| Metric | T (text) | A2 (audio2) |
|---|---|---|
| 30-min soak peak / growth (MB) | 2722.2 / -94.1 | 3294.6 / 0.0 |
| 30-min soak turns / latency first→last (ms) | 621 / 332.4→369.5 | 581 / 259.8→383.5 |
| Overall run peak RSS (MB) | 2722.2 | 3294.6 |

## Measurement notes and fixes

- Old-audio stop timing is now measured from the server's `barge`/`cancelled` message to the
  last old-turn audio frame received by the client, across barge, cancel and new-turn paths.
- Resume latency is now measured on the real-time playback clock from the end of the side
  answer's audio to the first resumed audio sample (and the resumed audio arrival time relative
  to the end of the side answer), replacing the receive-time estimate that always read 0.
- The scripted Core seed (`nexus-core/scripts/scripted_manager_core.py`) now removes an approval
  from `runtime.approvals` when its future is answered: verified directly (before: 2 pending,
  after answering one: 1 pending).
- Harness bug found and fixed during the run (`evals/client.py`): `run_turn` put messages for a
  previous turn back into its stash and immediately re-read them in a loop, so I7 late-answer/forget
  turns timed out. The text suite 12 was rerun with the fixed client; the rerun rows replace the
  affected text suite 12 rows in this report.
- No `lfm_voice/*` code was changed. A2's weak I2 resume is recorded as measured behavior, not a fix.
- Tone suite inputs use Libra styles mapped from each item's tone (excited→excited, sad→sad,
  annoyed→serious, sarcastic→wry); the remaining 319 speech inputs use neutral style at normal pace.
- Voice rotation across all 8 Libra voices by item id is recorded per cache entry in
  `lfm-voice/evals/out/libra/index.json` (gitignored).

## Listening pack

- Not regenerated: `evals/listening.py` drives its own run and does not read the evaluation
  results, and its input keys are not part of this run's input accounting. The 2026-12-17
  listening pack remains at `lfm-voice/evals/out/listening/` if present.

