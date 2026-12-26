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

No request leaves the machine: the fake server is also the Core's HTTP(S) proxy and lists refused URLs under
`escaped`. A scenario's directory is always `/tmp/nxp-<uid>/<name>` (the Core hashes paths), locked against concurrent runs.

Record and check the Python Core in an environment without the `voice` extra: with it, `recorder` says `model_not_cached`
where the recording says `dependency_missing`.

`fake_lsp.py` and `fake_browser_use.py` stand in for a language server and for browser-use. A scenario with a stand-in must
assert that it was used: two Cores that refuse in the same words also match.

## Normalization (`harness.py`)

Placeholders replace ids, random tokens, times, ports, paths and measured durations. Also, because Python itself
differs between runs:

- `session.attention` and `log.retention` come from their own tasks: removed, and event numbers closed up.
- The maintenance timer's cursors and `event.expires` are masked.
- Byte counts, git-action request hashes and free disk space vary with printed times, ids and the machine: masked.
- Stored payloads are shown decompressed, with `sha_matches`; their addresses (hashes of ids and times) are numbered.

Do not widen these to make a Rust difference pass; a mask hides it for both Cores.
