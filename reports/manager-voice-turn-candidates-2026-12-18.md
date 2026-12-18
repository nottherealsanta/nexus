# Manager voice: end-of-turn candidates on suite 17 (2026-12-18)

## Candidates and revisions

Downloaded into the Hugging Face cache at these pinned revisions:

| Candidate | Repo | Revision | File(s) | Licence |
|---|---|---|---|---|
| OpenHRI Smart Turn Streaming | `OpenHRI/smart-turn-streaming` | `c2bffe455a2ab907de3f03ecb1d7ec2905c72442` | `smart-turn-v3.2-encoder-pooled.onnx` (31 MB), `eot-heads-v32.onnx` (0.7 MB) | BSD-2-Clause (model `LICENSE`; AMI manifests separately CC BY 4.0) |
| Pikaia Smart Turn v3.2-Interview | `pikaia-ai/smart-turn-v3.2-interview` | `3ae0f8039a3d619b8e00c456e2ab27ce435d3398` | `smart-turn-v3.2-interview.onnx` (32 MB FP32) | BSD-2-Clause (HF card and README; no separate LICENSE file in the repo) |

OpenHRI reference code: `github.com/OpenHRIai/smart-turn-streaming` (`eot/streaming.py`,
`eot/features.py`, `release/eval/ami_eval.py`, `release/rules/theta_tables.csv`). The adapter
uses the release's numpy Whisper log-mel (`whisper_logmel`), the encoder's pooled 384-d output,
last-second mel averaged to 20 x 50 ms steps, and `tau_feat = [tau / 2.5, log1p(tau), 0]` for
the heads, following the offline one-window path. Pikaia is a drop-in Smart Turn v3.2 ONNX with
the same right-aligned 8 s Whisper features and `WhisperFeatureExtractor(chunk_length=8)`.

## Evaluation method and OpenHRI mapping

`evals/turn_eval_candidates.py` reuses `turn_eval.py`'s suite 17 fixtures (40 standalone +
38 spliced incomplete, 50 complete including 10 user WAVs) and delegates the three baseline rows
to `turn_eval.evaluate`. Because `turn_eval.py` is being edited concurrently, its replay loop and
summary calculation were copied minimally into the candidate script (no hook existed for a
candidate that needs the trailing-silence duration). Classifiers run in-process at the harness
checks: 380 ms and 1200 ms of trailing silence, 2.5 s fallback, with the same audio windows.

OpenHRI publishes decision rules at 0.2 / 0.5 / 1.2 s of silence (`far5`, `far10`, `far15`; the
10% false-alarm rule `far10` has thresholds `(0.92, 0.98, 0.86)`). Our detector checks at 380 ms
and 1200 ms, so:

- the 380 ms check stands in for the 0.2 s head and uses the 0.2 s threshold, with the model
  given the actual trailing silence `tau = 0.38 s`;
- the 0.5 s head lies between our checks and is not separately run;
- the 1200 ms check is the 1.2 s head exactly (`tau = 1.2 s`);
- `combo-openhri` uses TurnSense >= 0.60 or (>= 1200 ms silence AND OpenHRI passes its 1.2 s
  threshold), analogous to the current combo rule.

RSS is the process RSS delta after importing `torch` and `transformers` and loading/running the
model once on 1 s of zeros, measured in a fresh subprocess per row.

## Results

Suite 17: standalone 40 incomplete, spliced 38 incomplete, complete 50 (incl. 10 user WAVs).

| Model | Standalone premature | Spliced premature | Complete latency med / p90 / mean | Complete fallback | Inference med / p90 | RSS added |
|---|---:|---:|---:|---:|---:|---:|
| TurnSense 1.1 int8 (0.60) | 15.0% (6/40) | 2.6% (1/38) | 0.380 / 2.500 / 0.829 s | 30.0% (15/50) | 22.0 / 52.5 ms | +289.7 MB |
| Smart Turn v3.2 fp32 (0.50) | 57.5% (23/40) | 23.7% (9/38) | 0.380 / 0.380 / 0.286 s | 6.0% (3/50) | 9.0 / 9.2 ms | +79.6 MB |
| **combo** (TurnSense >= 0.60 OR >=1200 ms & Smart fp32 >= 0.9) | 22.5% (9/40) | **2.6% (1/38)** | 0.380 / 1.200 / **0.543 s** | 8.0% (4/50) | 26.0 / 54.1 ms | +342.3 MB |
| Pikaia @ 0.5 | 82.5% (33/40) | 86.8% (33/38) | 0.380 / 0.380 / 0.159 s | 0.0% (0/50) | 17.2 / 17.2 ms | +69.8 MB |
| Pikaia @ 0.7 | 82.5% (33/40) | 68.4% (26/38) | 0.380 / 0.380 / 0.159 s | 0.0% (0/50) | 17.2 / 18.3 ms | (same) |
| Pikaia @ 0.9 | 57.5% (23/40) | 26.3% (10/38) | 0.380 / 0.380 / 0.201 s | 2.0% (1/50) | 18.2 / 20.3 ms | (same) |
| combo-pikaia @ 0.7 | 35.0% (14/40) | 26.3% (10/38) | 0.380 / 1.200 / 0.439 s | 0.0% (0/50) | 29.0 / 53.8 ms | +334.7 MB |
| combo-pikaia @ 0.9 | 27.5% (11/40) | 13.2% (5/38) | 0.380 / 1.200 / 0.439 s | 0.0% (0/50) | 29.6 / 54.4 ms | (same) |
| OpenHRI far10 (`0.92, 0.98, 0.86`) | 50.0% (20/40) | 26.3% (10/38) | 0.380 / 0.380 / 0.294 s | 4.0% (2/50) | 18.4 / 18.5 ms | +80.8 MB |
| OpenHRI far15 (`0.98, 0.88, 0.80`) | 40.0% (16/40) | 26.3% (10/38) | 0.380 / 1.200 / 0.416 s | 2.0% (1/50) | 18.4 / 19.9 ms | (same) |
| combo-openhri far10 | 30.0% (12/40) | 21.1% (8/38) | 0.380 / 1.200 / 0.465 s | 2.0% (1/50) | 29.5 / 55.5 ms | +338.2 MB |
| combo-openhri far15 | 30.0% (12/40) | 23.7% (9/38) | 0.380 / 1.200 / 0.465 s | 2.0% (1/50) | 29.1 / 55.1 ms | (same) |

Pikaia greatly over-predicts completeness on this suite: at 0.5, complete fallback is 0% but
86.8% of spliced incomplete pauses are cut off; even at 0.9 it cuts 26.3%. OpenHRI alone cuts
26.3% of spliced pauses under both far10 and far15; its combination with TurnSense reduces the
complete fallback to 1/50 but still cuts 21.1–23.7% of spliced pauses, well above combo's 2.6%.

## Recommendation

Neither candidate beats the current combo. Combo keeps the lowest qualifying spliced premature
rate (2.6%, matching TurnSense) with 8.0% complete fallback and 0.543 s mean latency. Keep the
existing default; no server default changes.

## Commands

From `lfm-voice/` (worktree `.venv`, `evals/out` and `evals/user_wavs` symlinked to the main
checkout's gitignored caches):

```
.venv/bin/python evals/turn_eval_candidates.py --json /tmp/turn_candidates.json --rss
```

Tail output:

```
model                      standalone premature  spliced premature  latency med / p90 / mean     complete fallback  inference med / p90
turnsense                   15.0% ( 6/40)           2.6% ( 1/38)     0.380 / 2.500 / 0.829 s      30.0% (15/50)  22.0 / 52.5 ms
smartturn-fp32              57.5% (23/40)          23.7% ( 9/38)     0.380 / 0.380 / 0.286 s       6.0% ( 3/50)  9.0 / 9.2 ms
combo-or-late-1200:0.9      22.5% ( 9/40)           2.6% ( 1/38)     0.380 / 1.200 / 0.543 s       8.0% ( 4/50)  26.0 / 54.1 ms
pikaia@0.5                  82.5% (33/40)          86.8% (33/38)     0.380 / 0.380 / 0.159 s       0.0% ( 0/50)  17.2 / 17.2 ms
pikaia@0.7                  82.5% (33/40)          68.4% (26/38)     0.380 / 0.380 / 0.159 s       0.0% ( 0/50)  17.2 / 18.3 ms
pikaia@0.9                  57.5% (23/40)          26.3% (10/38)     0.380 / 0.380 / 0.201 s       2.0% ( 1/50)  18.2 / 20.3 ms
combo-pikaia@0.7            35.0% (14/40)          26.3% (10/38)     0.380 / 1.200 / 0.439 s       0.0% ( 0/50)  29.0 / 53.8 ms
combo-pikaia@0.9            27.5% (11/40)          13.2% ( 5/38)     0.380 / 1.200 / 0.439 s       0.0% ( 0/50)  29.6 / 54.4 ms
openhri-far10               50.0% (20/40)          26.3% (10/38)     0.380 / 0.380 / 0.294 s       4.0% ( 2/50)  18.4 / 18.5 ms
openhri-far15               40.0% (16/40)          26.3% (10/38)     0.380 / 1.200 / 0.416 s       2.0% ( 1/50)  18.4 / 19.9 ms
combo-openhri-far10         30.0% (12/40)          21.1% ( 8/38)     0.380 / 1.200 / 0.465 s       2.0% ( 1/50)  29.5 / 55.5 ms
combo-openhri-far15         30.0% (12/40)          23.7% ( 9/38)     0.380 / 1.200 / 0.465 s       2.0% ( 1/50)  29.1 / 55.1 ms

RSS added (torch+transformers already imported):
  turnsense          +289.7 MB
  smartturn-fp32     +79.6 MB
  pikaia             +69.8 MB
  openhri            +80.8 MB
  combo              +342.3 MB
  combo-pikaia       +334.7 MB
  combo-openhri      +338.2 MB
```
