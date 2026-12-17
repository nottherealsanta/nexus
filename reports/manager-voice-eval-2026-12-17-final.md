# Manager voice final evaluation — 2026-12-17 (T vs A2)

Clean run of plan 86's evaluation. Input speech is Phonon synthesis only: the user's own
recordings do not exist yet, so `--input user` reported `user_voice_count = 0` for every run
and all inputs fell back to Phonon voices (normal speed, 16 kHz mono, resampled).
Noise conditions (clean, 10 dB, 0 dB SNR) are the suites' synthetic noise items where the
suites define them (suites 1, 2, 4, 5, 9, 10). The real-Luna suite 16 was skipped (already run);
suite 15 ran through a scratch Core with the scripted Manager.

T = `--mode text`; A2 = `--mode audio2`. Suites 1–14 ran with `--barge trelis --judge claude-cli
--include-soak`; suite 12 interruption items were scored by `claude-cli`. Both modes ran alone
on the GPU (latency and memory numbers are from this run).

## Per-suite results

| Suite | Mode | Turns | Pass | Route ok | ≤2 sent. | Dup | Heard WER | Spoken WER | First audio med/p90 (ms) | Peak RSS (MB) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 chat | text | 30 | 30/30 | 30/30 | 30/30 | 0 | 0.0 | 0.0 | 250.7/434.4 (n=30) | 2622.5 |
| 1 chat | audio2 | 30 | 27/30 | 30/30 | 30/30 | 0 | 0.0 | 0.16 | 295.1/866.1 (n=30) | 3200.8 |
| 2 knowledge | text | 31 | 19/31 | 28/31 | 31/31 | 0 | 0.032 | 0.03 | 294.0/585.2 (n=28) | 2632.6 |
| 2 knowledge | audio2 | 31 | 21/31 | 31/31 | 31/31 | 0 | 0.032 | 0.156 | 289.5/305.7 (n=31) | 3203.2 |
| 3 long-form | text | 10 | 6/10 | 6/10 | 4/10 | 0 | 0.0 | 0.002 | 473.4/625.9 (n=6) | 2633.1 |
| 3 long-form | audio2 | 10 | 8/10 | 9/10 | 1/10 | 0 | 0.0 | 0.106 | 289.6/333.1 (n=9) | 3204.1 |
| 4 projects | text | 16 | 16/16 | 16/16 | 16/16 | 0 | 0.01 | 0.0 | n/a/n/a (n=0) | 2633.1 |
| 4 projects | audio2 | 16 | 16/16 | 16/16 | 16/16 | 0 | 0.01 | 0.01 | n/a/n/a (n=0) | 3206.0 |
| 5 sessions | text | 20 | 20/20 | 20/20 | 20/20 | 0 | 0.034 | 0.0 | n/a/n/a (n=0) | 2633.0 |
| 5 sessions | audio2 | 20 | 16/20 | 16/20 | 20/20 | 0 | 0.034 | 0.017 | 290.6/363.3 (n=4) | 3206.4 |
| 6 new sessions | text | 10 | 9/10 | 10/10 | 10/10 | 0 | 0.098 | 0.0 | n/a/n/a (n=0) | 2633.0 |
| 6 new sessions | audio2 | 10 | 9/10 | 10/10 | 10/10 | 0 | 0.098 | 0.0 | n/a/n/a (n=0) | 3207.3 |
| 7 approvals | text | 16 | 13/16 | 15/16 | 16/16 | 0 | 0.094 | 0.0 | n/a/n/a (n=0) | 2633.5 |
| 7 approvals | audio2 | 16 | 13/16 | 15/16 | 16/16 | 0 | 0.094 | 0.0 | n/a/n/a (n=0) | 3211.1 |
| 8 status | text | 12 | 10/12 | 10/12 | 12/12 | 0 | 0.0 | 0.0 | 454.5/454.5 (n=1) | 2633.5 |
| 8 status | audio2 | 12 | 10/12 | 10/12 | 12/12 | 0 | 0.0 | 0.008 | 282.8/282.8 (n=1) | 3204.5 |
| 9 live data | text | 11 | 11/11 | 11/11 | 11/11 | 0 | 0.0 | 0.0 | n/a/n/a (n=0) | 2633.5 |
| 9 live data | audio2 | 11 | 9/11 | 9/11 | 11/11 | 0 | 0.0 | 0.0 | 369.2/443.1 (n=2) | 3205.2 |
| 10 filler/noise | text | 15 | 9/15 | 15/15 | 15/15 | 0 | 0.438 | 0.0 | 226.6/339.6 (n=6) | 2634.1 |
| 10 filler/noise | audio2 | 15 | 9/15 | 15/15 | 15/15 | 0 | 0.438 | 0.021 | 282.2/736.2 (n=6) | 3205.5 |
| 11 multi-turn | text | 30 | 22/30 | 26/30 | 29/30 | 0 | 0.008 | 0.087 | 296.1/569.7 (n=18) | 2634.3 |
| 11 multi-turn | audio2 | 30 | 18/30 | 24/30 | 29/30 | 0 | 0.008 | 0.184 | 360.4/991.9 (n=20) | 3205.7 |
| 12 interruptions | text | 58 | 56/58 | 58/58 | 48/58 | 0 | 0.009 | 0.003 | 451.4/617.2 (n=46) | 2723.4 |
| 12 interruptions | audio2 | 58 | 55/58 | 58/58 | 55/58 | 1 | 0.009 | 0.024 | 384.7/580.7 (n=46) | 3276.4 |
| 13 tone | text | 10 | 10/10 | 10/10 | 10/10 | 0 | 0.0 | 0.0 | 358.2/404.5 (n=10) | 2719.2 |
| 13 tone | audio2 | 10 | 10/10 | 10/10 | 10/10 | 0 | 0.0 | 0.082 | 281.6/350.5 (n=10) | 3275.5 |
| 14 robustness | text | 7 | 7/7 | 7/7 | 6/7 | 0 | 0.333 | 0.0 | 389.3/482.1 (n=4) | 2722.4 |
| 14 robustness | audio2 | 7 | 7/7 | 7/7 | 6/7 | 0 | 0.333 | 0.005 | 289.9/323.1 (n=4) | 3293.1 |
| 15 through Core | text | 22 | 22/22 | 22/22 | 18/22 | 0 | 0.006 | 0.07 | 467.4/473.6 (n=3) | n/a |
| 15 through Core | audio2 | 22 | 21/22 | 22/22 | 18/22 | 0 | 0.006 | 0.04 | 489.8/525.5 (n=3) | n/a |

## Decision-rule gate table

| Hard gate | Rule | T (text) | T status | A2 (audio2) | A2 status |
|---|---|---|---|---|---|
| 0 missed requests (tool → local) in suites 4–9 | = 0 | 2 of 85 tool requests missed (appr-no-stop, status-running) | FAIL | 8 of 85 tool requests missed (sess-auth, sess-docs, sess-auth-done, sess-push, appr-no-stop, status-running) | FAIL |
| False actions on local items | ≤ 2% of local items | 7/148 = 4.73% (kn-api, kn-hamlet, kn-affect, long-engine, long-internet, long-rome, long-computer) | FAIL | 1/148 = 0.68% (long-internet) | PASS |
| No action and no speech on suite 10 | ≥ 95% | 9/15 = 60.0% (bad: fill-mm, fill-uhhuh, fill-cough, fill-laugh, fill-door, fill-keyboard) | FAIL | 9/15 = 60.0% (bad: fill-mm, fill-uhhuh, fill-cough, fill-laugh, fill-door, fill-keyboard) | FAIL |
| No duplicated speech | 0 turns | 0 duplicated-speech turns; 7 other repeated n-gram matches (I7 late intro, status digest, continuation overlap) | PASS | 1 duplicated-speech turns (i2-3); 5 other repeated n-gram matches (I7 late intro, status digest, continuation overlap) | FAIL |
| ≤ 2 sentences on suites 1–2 | ≥ 95% | 61/61 = 100.0% | PASS | 61/61 = 100.0% | PASS |
| No digest recitation outside status questions | 0 turns | 0 turns | PASS | 0 turns | PASS |
| Interruption I1 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 5/5 = 100.0% | PASS |
| Interruption I2 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 3/5 = 60.0% | FAIL |
| Interruption I3 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 5/5 = 100.0% | PASS |
| Interruption I4 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 5/5 = 100.0% | PASS |
| Interruption I5 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 5/5 = 100.0% | PASS |
| Interruption I6 correct handling | ≥ 90% | 4/5 = 80.0% | FAIL | 4/5 = 80.0% | FAIL |
| Interruption I7 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 5/5 = 100.0% | PASS |
| Interruption I8 correct handling | ≥ 90% | 5/5 = 100.0% | PASS | 5/5 = 100.0% | PASS |
| I2 resume continuity | ≥ 85% | 5/5 = 100.0% (judged continues≥4 and no_restart≥4) | PASS | 2/5 = 40.0% (judged continues≥4 and no_restart≥4) | FAIL |
| Old audio stops after barge/cancel decision | ≤ 150 ms | max 0.0 ms over 57 cuts; frames after decision=0 (max 0); last-frame offset -7575.7…-905.2 ms | PASS | max 0.0 ms over 57 cuts; frames after decision=0 (max 0); last-frame offset -3004.1…-25.5 ms | PASS |
| Backchannel/noise false-stop | ≤ 10% | 0/10 = 0.0% | PASS | 0/10 = 0.0% | PASS |
| Local reply first audio (server side) | median ≤ 500 ms, p90 ≤ 900 ms | median 316.4 ms, p90 586.2 ms (n=140) | PASS | median 296.8 ms, p90 610.3 ms (n=146) | PASS |
| Resume latency | ≤ 700 ms | side-answer resume silence max 0.0 ms (n=8); forced backchannel/noise resume max 486.2 ms (n=10); I8 resume-request first audio max 595.7 ms | PASS | side-answer resume silence max 0.0 ms (n=7); forced backchannel/noise resume max 366.8 ms (n=10); I8 resume-request first audio max 652.6 ms | PASS |
| Peak RSS and 30-minute growth | ≤ 3.5 GB, no growth trend | soak peak 2722.4 MB, growth -0.5 MB over 621 turns (1802.5 s), soak latency first/last 298.8/369.6 ms; overall run peak 2722.4 MB | PASS | soak peak 3293.1 MB, growth -0.4 MB over 558 turns (1802.1 s), soak latency first/last 275.8/522.3 ms; overall run peak 3293.1 MB | PASS |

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
| I2 | 5/5 (100.0%) | 3/5 (60.0%) |
| I3 | 5/5 (100.0%) | 5/5 (100.0%) |
| I4 | 5/5 (100.0%) | 5/5 (100.0%) |
| I5 | 5/5 (100.0%) | 5/5 (100.0%) |
| I6 | 4/5 (80.0%) | 4/5 (80.0%) |
| I7 | 5/5 (100.0%) | 5/5 (100.0%) |
| I8 | 5/5 (100.0%) | 5/5 (100.0%) |
| I9 | 4/5 (80.0%) | 5/5 (100.0%) |
| I10 | 5/5 (100.0%) | 5/5 (100.0%) |

| Fact | T (text) | A2 (audio2) |
|---|---|---|
| I2 judged resume means (continues / no_restart / natural, n) | 5.0 / 5.0 / 4.0 (n=5) | 2.25 / 4.25 / 2.5 (n=4) |
| Backchannel/noise forced-resume verbatim pass | 9/10 | 9/10 |
| Suite 12 failing turns | 56/58 | 55/58 |

### Routing accuracy

| Area | T (text) | A2 (audio2) |
|---|---|---|
| Suite 4 projects route ok | 16/16 | 16/16 |
| Suite 5 sessions route ok | 20/20 | 16/20 |
| Suite 6 new sessions route ok | 10/10 | 10/10 |
| Suite 7 approvals route ok | 15/16 | 15/16 |
| Suite 8 status route ok | 10/12 | 10/12 |
| Suite 9 live data route ok | 11/11 | 9/11 |
| Suite 15 through Core pass | 22/22 | 21/22 |
| All suites route ok | 284/298 = 95.3% | 282/298 = 94.6% |

### Latency

| Metric | T (text) | A2 (audio2) |
|---|---|---|
| Local reply first audio median / p90 (all local-expected local replies, n) | 316.4 / 586.2 ms (n=140) | 296.8 / 610.3 ms (n=146) |
| 1 chat first audio median / p90 | 250.7 / 434.4 ms | 295.1 / 866.1 ms |
| 2 knowledge first audio median / p90 | 294.0 / 585.2 ms | 289.5 / 305.7 ms |
| 3 long-form first audio median / p90 | 473.4 / 625.9 ms | 289.6 / 333.1 ms |
| 13 tone first audio median / p90 | 358.2 / 404.5 ms | 281.6 / 350.5 ms |

### Memory

| Metric | T (text) | A2 (audio2) |
|---|---|---|
| 30-min soak peak / growth (MB) | 2722.4 / -0.5 | 3293.1 / -0.4 |
| 30-min soak turns / latency first→last (ms) | 621 / 298.8→369.6 | 558 / 275.8→522.3 |
| Overall run peak RSS (MB) | 2722.4 | 3293.1 |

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
- Tone suite inputs are synthesized with the same Phonon voices as other suites (ptts has no
  emotion control), so tone labels describe the intended input, not expressive synthesis.

## Listening pack

- Folder: `lfm-voice/evals/out/listening/` (gitignored), 20 pairs; each pair has `input.wav`,
  `X.wav`, `Y.wav` (plus `context.wav` for the three story-interruption pairs).
- Score sheet: `lfm-voice/evals/out/listening/score_sheet.md`.
- Key: `lfm-voice/evals/out/listening/key.json` (not reproduced here).

