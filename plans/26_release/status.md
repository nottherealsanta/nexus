# 0.26 Rust Core: status

What is done and proven, and what is not. Updated as each phase lands.

## Now (2026-12-26, 07:45): not usable yet

No turn has run on the Rust Core. Two things block it: `nx-runtime` does not compile, and most server routes are missing.

| Crate | State | Tests now |
| --- | --- | --- |
| nx-base, nx-types | Done | 11 + 5 pass |
| nx-config | Done; 880 permission decisions and 340 config edits equal Python | 8 pass |
| nx-store | Ported; Python and Rust read each other's databases. More tests and a large-database check open | 29 pass |
| nx-llm | Ported; not reviewed | 7 pass, too few |
| nx-tools | Ported; tool definitions and 520 edit cases equal Python. More tests open | 15 pass |
| nx-files | Ported | 48 pass, 3 fail |
| nx-mcp | Ported; protocol negotiation and OAuth checks unfinished | 6 pass, 1 fails |
| nx-lsp, nx-workers | Ported; not reviewed | 8 + 5 pass |
| nx-browser | Ported | 60 pass, 3 fail |
| nx-recorder | Ported; no scheduling comparison with Python | 74 pass |
| nx-voice | Ported; not reviewed | 53 pass |
| nx-manager | Partly: no call worker loop, no live-voice glue, no web tools | 12 pass |
| nx-services | Ported; not reviewed | Hangs |
| nx-runtime | **223 compile errors; about 60% of the Python code is missing** | None |
| nx-server | 18 of 282 routes; the rest are listed in `routes::PENDING` | 16 pass |
| nexus (CLI) | In progress | Not run |

The parity harness covers 209 of 284 routes and passes on the Python Core. It has not run against Rust.

## Log

- 2026-12-26 00:00 to 00:55: phase 0 landed; the leaf crates started.
- 00:55: the provider's rate limit stopped several builders. `nx-mcp` was left half-edited, so nothing above it could
  compile, and `nx-runtime` was written without a compiler. All work stopped at 03:23.
- 07:25: resumed; `nx-mcp` repaired; every crate but `nx-runtime` compiles.

## Rules learned

- At most five builders at once, and they do not start helpers, because of the rate limit.
- A crate that others depend on is never left uncommitted in a state that does not compile.

## Build budget

`nexus-core/target` is 17 GB, over the 15 GB limit; 82 GB free. `lane-c` is removed once its builders have moved.
