# Tool output efficiency: return the evidence the task needs

**First round landed in the Rust Core, 2026-12-27** ([what landed](#first-round-what-landed-and-what-did-not)); the
rest is a proposal. This is a follow-up to [plan 89](../plans/complete/89-token-efficiency.md), not a prerequisite for 0.26;
current behavior is in [tools](tools.md). The [Rust Core measurements](../plans/complete/26_release/status.md#speed-on-that-database-paritybenchpy-60-sessions-release-build)
address the cost of processing history. This proposal addresses how much text enters history in the first place.

**First target:** halve the total tool-result characters per completed task on matched workloads, including follow-up
retrievals, without reducing task success or losing access to evidence. This is a target, not a measured saving.
Do not halve every output limit: splitting the same text over twice as many calls can make the task slower and more expensive.

## Where the text comes from

The read-only `scripts/token-usage-report` counted **176.8 million characters** of tool results over 42,352 requests
from 2026-12-20 03:39 to 2026-12-27 03:39 UTC. It found 7,634 results with apparent clipping markers. These are
observations of local usage, not a controlled comparison of Python and Rust or a claim about every installation.

| Tool | Results | Mean characters | 90th percentile | Approx. million characters | Estimated token-equivalents across later requests |
| --- | ---: | ---: | ---: | ---: | ---: |
| `bash` | 33,183 | 3,481 | 10,581 | 115.5 | 2.11B |
| `code` | 4,106 | 6,515 | 11,063 | 26.8 | 288.3M |
| `read` | 5,833 | 3,898 | 11,934 | 22.7 | 328.5M |
| `bash_output` | 1,674 | 1,070 | 1,736 | 1.8 | 27.0M |
| `grep` | 830 | 2,461 | 6,677 | 2.0 | 13.4M |

The table shows selected tools. Characters are not bytes. The last column estimates `characters / 4 × later requests`
within the same session and window. It illustrates why a verbose result early in a long session matters more than
one at the end. It is neither an exact tokenizer count nor a bill: 98.4% of reported input tokens were cached.

A separate read-only sample grouped Bash results by the first matching command pattern, in the order below.
It joined `turn_tool` arguments to stored tool-result parts by session and call ID. The seven-day window moved
slightly between reports. Compound commands and words in arguments can be misclassified; these are leads, not proof
that any particular call was unnecessary.

| Bash category | Matched calls | Million characters |
| --- | ---: | ---: |
| Test/build commands | 6,762 | 15.4 |
| Git diff/show | 1,800 | 5.9 |
| File reads (`cat`, `head`, `sed`, `tail`, `awk`) | 19,906 | 88.8 |
| Search (`rg`, `grep`, `find`) | 1,224 | 1.9 |
| Other Git | 606 | 0.3 |
| Python | 2,078 | 2.7 |
| Other | 806 | 0.5 |

**The file-read row above is too high.** A second pass (below) split each command into its shell segments. Moving the
same text from `bash` to `read` would not be a win; measure the amount actually returned.

### Why the stress test looks different

The large [fixture generator](../nexus-core/nexus/bench/fixture.py) deliberately produces a 5,000-turn session.
It assigns synthetic tool results 4–47 KiB of text and periodically allows a 512 KiB result. It writes messages
directly, not through the normal tool filters. In the measured session, 4,940 tool messages occupied 136.8 MB of
stored parts, versus 9.0 MB for 9,940 assistant messages and 0.8 MB for 5,000 user messages. Just 12 tool messages
exceeded 500,000 bytes; the other 4,928 still accounted for 130.5 MB. The 93% tool share is **not** a production estimate.
Keep this fixture unchanged to detect memory regressions; use real tool execution to evaluate output reductions.

### The Bash calls again, split into shell segments

The sample above took the first pattern found anywhere in a command, so `cargo test | tail` could count as a file read.
Splitting commands on unquoted operators and pipes (same week, 33,113 calls, still a syntactic estimate) gives:

| Bash call | Calls | Million characters |
| --- | ---: | ---: |
| Reads of one file | 1,818 | 10.8 |
| Reads of several files or ranges | 1,439 | 11.5 |
| A search and a file read in one command | 6,940 | 39.2 |
| A file read filtered by a pipe | 707 | 2.6 |
| `head` or `tail` trimming another command | 12,456 | 29.9 |
| Git, listings or builds together with a file read | 2,009 | 6.4 |
| Scripts, writes and the rest | 7,744 | 14.9 |

Plain file reads are 22.3 million characters, not 88.8. About 11% of that repeats lines the session had already read.
Agents mostly use the shell to search and read several places in one call. Why they choose it is inferred, not recorded.

## First round: what landed and what did not

In the Rust Core only (user, 2026-12-27); each has a row in the [porting ledger](porting-ledger.md).

| Change | Last week's figures | State |
| --- | --- | --- |
| Bash results clip at 8,000 characters, not 12,000 | 5,019 of 31,918 results were longer; up to 14.0M of 111.0M characters (13%) less, before any follow-up reads | Landed |
| `grep` takes `context`, the lines around each match | Aimed at the 39.2M of search-and-read commands; the saving depends on agents using it | Landed |
| A finished job's notice leaves out what `bash_output` already returned | 406 notices repeated about 0.34M characters | Landed |
| Fold passing tests and build progress at any size | 0.17M of 114.5M characters (0.15%), replayed on stored results. A first estimate of 5.4M assumed one line per passing run | Not merged (`26/output-filter`, `7cca69b8`): too little for 680 added lines and another way to hide output |
| Outline, symbol or several files in one `read` | Plain reads are smaller than assumed; several files per call returns the same text plus line numbers | Not built |
| Return a reference for any repeated identical result | About 0.17M characters across all tools | Not built |

No task has been run before and after, so none of this shows an effect on task success. Next: a week of real use on the
Rust Core, then the same reports, watching for more follow-up calls after clipped results and for use of `context`.

## Changes to try, in order

### 1. Make narrow reads easier than shell dumps

- Find out why agents choose Bash despite existing guidance. Separate simple reads from pipelines, generated files,
  unsupported formats, multi-file comparisons and cases where the dedicated tools lack a needed operation.
- Prefer existing LSP symbols, definitions and references, then a bounded read of the relevant lines. Prototype
  `read(path="turn.rs", mode="outline")` and `read(path="turn.rs", symbol="Agent::run")` only if the existing
  workflow is insufficient. These are proposed examples, **not supported parameters**.
- Return path, version, line range and enough surrounding code to interpret the result. For ambiguous names, offer
  candidate locations. If symbols are unavailable or stale, use scoped search and explicit line ranges. Keep a way
  to request the complete file. An outline is not evidence that unseen lines were inspected for an edit.
- Start Git review with `git diff --stat`, then fetch relevant files or hunks. Prefer paths or counts before broad
  search matches. Preserve legitimate shell pipelines; do not silently rewrite commands or bypass permission checks.

### 2. Summarize test and build output before it enters history

Extend the existing Bash filter rather than adding another log store. Fold progress, empty test suites and repeated
success lines. Keep exit status, failed pipeline stages, relevant warnings, failing names, locations, diagnostics and
an explicit retrieval reference. Count only completed suites; never turn an interrupted or unrecognized run into a
success. Fall back to marked excerpts when parsing is uncertain. Illustrative results:

```text
Exit 0 · 989 passed, 0 failed, 0 ignored · 42.3 s
[Progress omitted; inspect bash_output(job_id="job_123", offset=0)]
```

```text
Exit 1 · 987 passed, 2 failed
session_history — expected 42, got 41 (tests/history.rs:187)
cache_refresh — timeout after 5 s (tests/cache.rs:92)
[Failure excerpts; inspect bash_output(job_id="job_124", offset=0)]
```

### 3. Retrieve large results on demand

```mermaid
flowchart TD
    A[Tool result] --> B{Small and relevant?}
    B -->|Yes| C[Return directly]
    B -->|No| D[Retain within storage limits]
    D --> E[Show evidence, omissions and reference]
    E --> F{More detail needed?}
    F -->|Yes| G[Search or fetch a range]
    F -->|No| H[Continue task]
```

- Reuse `bash_output` and the `code` kernel's `outputs` store. Filter there and print decisive excerpts, not entire
  nested results. Avoid repeating the same log in a tool result, a completion notice and a later retrieval.
- Include retained size, range or cursor, and how to retrieve more. Distinguish omitted from dropped, expired or
  unavailable content. Never promise a full log when only a prefix survived. Keep retention bounded and scoped to
  the authorized session; do not leak credentials, bypass redaction or make a second unbounded in-memory copy.
- The timeline must show exactly what the model received, including notices and subsequent retrievals in order.
  Do not retroactively shorten canonical history, alter signed reasoning or rewrite an active request prefix.

### 4. Avoid returning unchanged evidence twice

Extend existing identical-read suppression to overlapping ranges, repeated searches, unchanged diffs and repeated
build logs only where equivalence is provable. Return new or changed ranges plus an explicit reference to the earlier
call. Include path, file version, query, options and relevant repository state in the comparison. Never infer equality
from the command string alone. A repeated build must still run when requested and report its **new** status.

Do not suppress errors, previously clipped or unseen content, changed files, or evidence no longer available in the
current context after a handoff or fork. Support an explicit re-read. Keep edit freshness checks independent of output
suppression. Do not add a model call to summarize every result.

## Measure before changing defaults

The existing limits are safety ceilings, not recommended response sizes: `read` defaults to 2,000 lines with a
30,000-character output bound, `grep` defaults to 100 matches, foreground Bash normally caps at 8,000 characters (12,000 until 2026-12-27),
`bash_output` pages at most 30,000, and `code` normally shows up to 10,000 characters of stdout. Notices can add text.
See [tools](tools.md) for exceptions, existing filters and retrieval behavior.

1. Establish a fresh baseline with `scripts/token-usage-report --since 7`, `scripts/tool-usage-report --since 7`
   and `scripts/code-usage-report --since 7`. Record the time window, Core revision, model mix and task mix. Report
   aggregates, not private commands or output. Compare with [plan 89's earlier baseline](../plans/complete/89-token-efficiency.md), §1.
2. Run paired tasks on the same checkout: symbol lookup, multi-file edit, changed and unchanged re-read, a large diff,
   passing and failing builds, an interrupted pipeline, and retrieval after clipping or eviction. Include tasks that
   need the full output. Use offline fixtures first; obtain approval before any paid or live-provider trial.
3. Count all result characters, including notices and follow-ups, per completed task. Also report failures and
   abandoned tasks, call count, repeated reads, retrievals, clipping, elapsed time, peak RSS, database growth,
   request bytes, cached and uncached tokens, context growth and handoffs. Check that savings do not just move
   from one tool to another or from memory to unbounded disk storage.
4. Require correct answers, successful edits, complete failure evidence, no silent omissions and working retrieval.
   Reject changes that reduce completion quality or materially increase round trips or latency. Test one change at a
   time. Tool wording and defaults remain proposals until these checks pass.

## Lower-level follow-ups

Reducing the source text complements, but does not replace, efficient handling of genuinely large requests. Keep
these experiments separate from the 50% tool-text target:

- Profile the full request clone held for retries and copies retained for cache warming. Share immutable data where
  possible, preserving exactly the same model, tools, signed blocks and request prefix across attempts.
- Evaluate lazy history loading, streaming provider serialization and bounded HTTP buffers. Preserve validation,
  byte limits, key order, replay and error behavior before sending any request. Do not drop context to hit an RSS goal.
- Reuse unchanged encoded history only if invalidation is reliable across model, tool, media, permission and history
  changes. Account for the memory of the cache itself and test concurrent subagents.
- For the roughly 147 MB mock context stress case, 250–300 MiB peak RSS is a next experiment and below 200 MiB a
  longer-term streaming goal, not a forecast. Measure against the same fixture and compare response bytes.
