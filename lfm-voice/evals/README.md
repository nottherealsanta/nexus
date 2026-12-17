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

To evaluate with the user's voice where a recording exists (other items fall
back to Phonon synthesis), add `--input user` to `evals.run`:

```
uv run python -m evals.run --mode text --suite chat --input user
```

The run prints and records in `results-*.json` how many items used the user's
voice (`user_voice_count`, `user_voice_items`).
