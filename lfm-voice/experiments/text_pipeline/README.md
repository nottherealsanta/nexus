# Manager voice text-pipeline experiment

Compares three Manager-voice pipelines on the same audio: A current LFM3-Audio,
B Cohere transcript -> LFM3-1.7B router -> LFM3-1.7B chat, C Cohere transcript ->
one LFM3-1.7B call with chat + routing + tools. See
`reports/manager-text-pipeline-2026-12-16.md` for results.

Run from `lfm-voice` (defaults to both 4-bit and 8-bit text models; pass
`--text-models 4bit` or `--text-models 8bit` to run one precision):

```sh
uv run --with 'ptts>=0.4.1,<1' python experiments/text_pipeline/run.py
```

The test set is in `testset.py`; synthesized WAVs and listening samples go to
`out/` (gitignored). The run also rewrites the report.
