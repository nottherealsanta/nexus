# Manager voice text-pipeline experiment

Compares Manager-voice pipelines on the same audio: A current LFM3-Audio, A2
LFM3-Audio two passes with Cohere transcribing concurrently, the text default T
(Cohere transcript -> LFM3-1.7B-4bit one-pass chat/routing -> Phonon Sterling),
and the earlier B/C text two-pass/one-pass variants (kept in code for
reference). See `reports/manager-text-pipeline-2026-12-16.md` for results.

Run from `lfm-voice` (the default runs A, A2, A2s and T, each in its own fresh
process so memory measurements contain only that variant's models; pass
`--variants A,A2,T` to choose, or `--single T` for one in-process run):

```sh
uv run python experiments/text_pipeline/run.py
```

The test set is in `testset.py`; synthesized WAVs, results and listening
samples go to `out/` (gitignored). The run also updates the dated section of
the report.
