# Parity harness

Starts a Core as a real process on a scratch home, points its providers at `fake_provider.py`, drives it over HTTP and
compares what it answers, streams, stores and sends to the provider with `golden/`, recorded from the Python Core.

```sh
cd nexus-core
uv run python parity/run.py check --core python                 # or --core "path/to/nexus serve"
uv run python parity/run.py check --core python retry mcp       # selected scenarios; --jobs N
uv run python parity/run.py record                              # rewrite golden/ from the Python Core
uv run python parity/run.py home /tmp/some-home                 # leave a populated home for the other Core to open
uv run python parity/routes.py                                  # server routes and the scenarios that reached them
```

## Accepted differences (`accepted/`)

Where the Rust Core differs from the Python Core on purpose, `golden/` stays as recorded and `accepted/` declares the
difference in two parts:

- `texts.json`, edited by hand: an ordered list of `{reason, ledger, old, new}` text substitutions, such as a reworded
  tool description. `check` reads the golden file back into its JSON value, replaces every `old` with `new` (also in
  JSON held inside a string) and renders it again. Write `old` long enough to match only the intended place. A
  structured value needs one entry per spelling (spaced JSON, compact JSON, the stored typed encoding).
- `<name>.diff`, written by `accept`: the exact unified diff from that substituted text to the Rust output, for what
  the texts do not explain, such as a request's length and token estimate.

```sh
uv run python parity/run.py accept --core "path/to/nexus serve"   # write or remove accepted/*.diff only; or name scenarios
```

`check` with a Rust Core passes a scenario whose output equals the substituted golden text (`ok <name>`), or whose diff
from it equals the accepted file byte for byte (`ok <name> (accepted difference)`). An accepted file whose difference no
longer occurs fails as stale, and so does a substitution never used in a run of all scenarios.
`check --core python` ignores `accepted/` and compares with the golden file alone, and `accept` refuses `python`.

Every accepted difference must trace to a row in [docs/porting-ledger.md](../../docs/porting-ledger.md) (`ledger`
quotes the start of its row). Read the diffs before committing them: `accept` is never used to silence an unexplained
difference. After a new golden recording or another deliberate change, accept again.

No request leaves the machine: the fake server is also the Core's HTTP(S) proxy and lists refused URLs under
`escaped`. A scenario's directory is always `/tmp/p<uid>/<name>` (the Core hashes paths), locked against concurrent runs; its
resolved path has the same length on macOS (`/private/tmp/...`) and Linux (`/tmp/...`) so the lengths and token counts the
Core computes from it match.

Record and check the Python Core in an environment without the `voice` extra: with it, `recorder` says `model_not_cached`
where the recording says `dependency_missing`. The same holds for the Rust Core's sidecar: `NEXUS_SIDECAR_PYTHON` names
another interpreter, and `nexus check` builds one without voice in `target/parity-sidecar`.

`fake_lsp.py` and `fake_browser_use.py` stand in for a language server and for browser-use. A scenario with a stand-in must
assert that it was used: two Cores that refuse in the same words also match.

## Normalization (`harness.py`)

Placeholders replace ids, random tokens, times, ports, paths and measured durations. Also, because Python itself
differs between runs:

- `session.attention` and `log.retention` come from their own tasks: removed, and event numbers closed up.
- The maintenance timer's cursors and `event.expires` are masked.
- Byte counts, git-action request hashes and free disk space vary with printed times, ids and the machine: masked.
- Stored payloads are shown decompressed, with `sha_matches`; their addresses (hashes of ids and times) are numbered.
- Values that describe the machine rather than either Core are placeholder fields, replaced in the golden and the actual
  answer alike: the container runtime (`kind`, `state`, `detail`), the `ripgrep` service (`path`, `version`,
  `install_command`), the default voice model (`stt_model`, and the `repo`/`revision`/`size`/`cache_path` of its status),
  `lsp.max_memory_mb`, the Python LSP `server` path, directory entry `size` (file-system block size), and file
  `revision` hashes (which cover the scratch path).

Do not widen these to make a Rust difference pass; a mask hides it for both Cores.
