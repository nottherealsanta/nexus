# nexus-sidecar

The parts of Core that stay Python. Install with `uv sync` here (`uv sync --extra voice` for voice models).
Core finds the interpreter through `NEXUS_SIDECAR_PYTHON`, then `.venv` here in a source checkout, then
`<prefix>/share/nexus/sidecar/.venv` for an installed `<prefix>/bin/nexus`.

## `python -I -m nexus_sidecar.kernel`

One per Core, started on first use. JSON lines on stdio. It exits when stdin closes, so it cannot outlive Core.
Core owns ids, limits, tool dispatch, approvals, events, retention, timeouts and cancellation.

Request `{id, op, kernel, ...}`; answer `{id, ok}` or `{id, error, crashed}`. Ids are multiplexed.

| op | fields | `ok` |
| --- | --- | --- |
| `restore` | `limits` | worker ready, with the saved heap |
| `checkpoint` | | heap saved, worker released |
| `close` | | worker and heap dropped |
| `feed` | `code`, `names` (host functions) | `{value}` (its repr) or `{failed, crashed}` |
| `set` | `name`, `value` | assigns a sandbox variable |
| `store` | `init`, `remove`, `key`, `alias`, `text` | updates the `outputs` dict |
| `variables` | `code`, `names` | `{names, variables}` |

During `feed` the sidecar also sends `{id, print}` and `{id, call, name, args, kwargs}`. Core answers a call with
`{reply: call, value}` or `{reply: call, raise}` (a `RuntimeError` in the cell). `{op: "cancel", target: id}`
cancels a request; it gets no answer.

## `python -I -m nexus_sidecar.extension [parse]`

User tools run in this environment, so `anyio`, `httpx`, `orjson`, `pillow`, `pyyaml`, `tomlkit` and `websockets`
are installed for them, as they were in the Python Core. Core itself does not use them here.

One process per use; one JSON object in on stdin, one out on stdout.

- run: `{source, path, args, memory_mb}` → `{ok: true, result}` or `{ok: false, error}`. Prints go to stderr.
- parse: `{files: [path]}` → `{files: [{tool} | {error}]}`, read with `ast`, never executed.
