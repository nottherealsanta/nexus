# Manager voice evaluation (`evals/`)

Suites 1–14 live in `suites/*.json`. Run them from `lfm-voice/` with
`uv run python -m evals.run --mode text|audio2|audio --suite <name>` (see the
main `README.md` for the runner and report overview).

## Recording the user's voice

The prompts in `record_prompts.json` are drawn from the existing suites so each
recording maps to a suite item id (`user_wavs/<item-id>.wav`): 40 chat and
knowledge, 40 Nexus (projects, sessions, new sessions, approvals, status),
20 interruption lines, and all 10 tone items in suite 13 (with the tone to act
out shown on screen).

From `lfm-voice/`:

```
uv run python -m evals.record --dry-run   # list prompts and check ids/texts against suites/*.json
uv run python -m evals.record             # record interactively
```

Controls: **Enter** starts recording and **Enter** stops it (it also auto-stops
after about 1.5 s of silence); **r** redoes the prompt; **s** skips it; **q**
quits. Already recorded prompts are skipped on restart, so the session is
resumable. Recordings are saved as 16 kHz mono WAVs in `evals/user_wavs/<id>.wav`
with `evals/user_wavs/manifest.json`; that directory is gitignored — never
commit recordings, they are the user's voice.

Check microphone capture without writing to `user_wavs/`:

```
uv run python -m evals.record --test-record 1 --out-dir /tmp/nexus-record-test
```

To evaluate with the user's voice where a recording exists, add `--input user`
to `evals.run`. Speech inputs without a recording use Phonon synthesis by default
(`--synth phonon`). For Libra-TTS inputs, pre-generate the cache with the
nexus-wake training project (the only project with the `libra-tts` package), then
select `--synth libra`:

```
# from the Prime repository root
uv run --project ~/repos/nexus-wake/training python lfm-voice/evals/libra_synth.py
# from lfm-voice/
uv run python -m evals.run --mode text --suite chat --input user --synth libra
```

`libra_synth.py` writes 16 kHz mono WAVs and `index.json` (text, voice, style,
pace, seed) to the gitignored `evals/out/libra/`. Voices rotate deterministically
across all 8 fixed Libra voices by item id; style is neutral/normal pace except
suite 13 tones mapped to the closest Libra style (excited→excited, sad→sad,
annoyed→serious, sarcastic→wry). Synthetic non-speech noise and 10 dB/0 dB SNR
mixing are unchanged and apply on top of Libra speech. With `--synth libra` a
missing cache entry is a hard error naming the missing text (no Phonon fallback).

The run prints and records in `results-*.json` how many items used the user's
voice (`user_voice_count`, `user_voice_items`), per-item `input_meta.input_source`
(user / libra / noise / phonon / recorded) and source counts
(`input_source_counts`, `input_source_row_counts`).
