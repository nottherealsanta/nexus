# Tool improvements from session history

Status 2026-12-12: **implemented with follow-up** (see verification below). This plan comes from a read-only analysis of `~/.nexus/nexus.db` covering
2026-11-23 to 2026-12-10: about 88,900 direct tool calls, whose text results total 264 MB, plus 650 MB of read images
and 256 MB of screenshots. Four sub agents did the analysis, one per tool group. The `code` tool is covered separately
in [plan 72](72-code-tool-usage.md) and [plan 73](../73-code-shared-tree-data.md).

Every change keeps the frozen request prefix. A tool description or agent prompt is fixed when a session is created,
so description and prompt changes apply to new sessions only. Behavior changes inside a tool apply at once and must
stay compatible with the frozen schemas of older sessions.

## Where the bytes and errors are

| Tool | Calls | Share of text output | Error rate | Main finding |
| --- | ---: | ---: | ---: | --- |
| bash | 44,015 | 41.0% (107 MB) | 0.15% flagged, ≥3.3% non-zero exit | 64 MB is file viewing (`cat`/`sed -n`) and search through bash, 85% of it by DeepSeek Flash. Cargo output is about 61% progress noise |
| code | 5,010 | 26.0% | 10.3% | Plans 72 and 73 |
| read | 12,029 | 21.4% (+650 MB images) | 1.0% | A clipped read claims a range it did not show. 1,416 identical re-reads. Images are full size |
| grep | 3,974 | 4.3% | 1.4% | `^` used as a file dump (20% of grep bytes). Repeated path prefixes (13%). `rg` is not installed |
| bash_output | 3,413 | 1.8% | 0.1% | 790 of 803 polls in the heaviest jobs came before the job finished. 461 KB of output re-read from offset 0 |
| browser_exec | 3,678 | 0.9% | 5.4% | 184 errors hide the exception inside a wrapper: 67 JS evaluations, 45 `SyntaxError`, 12 awaiting a non-awaitable |
| browser_screenshot | 934 | 0.2% (+256 MB images) | 1.8% | Mean about 1,570 image tokens each at the 1800 px default; 1200 px would save about 34% |
| edit / patch / write | 11,416 | 0.4% | 2.9% / 3.8% / 8.3% | 184 outside-workspace refusals (80 for `/tmp`). 177 near-miss failures with no file context. Foreign argument names |
| change_session_directory | 293 | 0.6% | 0.7% | Identical `AGENTS.md` re-delivered 32 times in 15 sessions (267k chars) |
| web_fetch / web_search | 186 | 0.2% | 27.5% / 16.9% | 11 empty pages with no next-step hint. 9 search failures reading only "the search request failed" |
| ask / worktree / skill | 505 | 0.6% | 16% / 22% / 3% | Label-length validation (16 of 17 fixed on retry). `create` without `path`. Missing skill resources |
| session reports | 1,251 delivered | — | — | Median 2.6k chars; 30 over 10k; 60% of one heavy parent's stored conversation |

Verified at baseline (before this work):
- `clip()` (`nexus-core/nexus/tools/base.py:71`) keeps the head and tail and drops the middle.
- `rg` is not on this machine's `PATH`.
- `bash_output` has no wait or cursor option (`nexus-core/nexus/tools/bash.py`).
- The workspace check (`tools/base.py:64`) refuses `/tmp` for mutating tools, while `bash` can write there freely.

## Recommended changes

### A. Shell: `bash`, `bash_output`, `bash_kill`

1. **Retained full output and an honest clip.** When a foreground result exceeds the cap, keep the full output as a
   finished job log and say so in the clip notice, e.g. "full output: `bash_output(job_id=…, offset=…)`". The agent
   can then page instead of re-running a build. Evidence: 226 clipped results, and 7,094 commands piped through
   `| tail` to avoid clipping.
2. **Collapse known progress noise.** Lines like `Compiling x v1.2`, `Downloaded …`, `Checking …` and `Fresh …`
   become one line, e.g. `[312 cargo progress lines collapsed]`. Errors, warnings and test results are kept
   verbatim, and the retained log from item 1 keeps everything. Start with cargo, where 61% of the sampled bytes were
   noise; the pytest and npm samples showed none worth collapsing. Add other tools only after measuring them.
3. **`bash_output` waits and reads incrementally.**
   - Add `wait` (seconds, capped at 600): return as soon as the job finishes or new output arrives, rather than
     polling. Evidence: 2,921 polls of a running job and 596 "no output yet" results.
   - Make the default read incremental, returning only output after the last read for this job. `offset=0` still
     reads from the start. Evidence: at least 461 KB of output re-read; 238 multi-poll jobs never passed an offset.
   - The description says "wait with `bash_output(wait=…)`; you are notified when the job finishes".
4. **Record the exit status.** Store the command's exit code (and timeout or killed) in the tool record, so
   unsuccessful commands are visible without parsing the text. `is_error` stays reserved for tool failures. Evidence:
   65 flagged errors against at least 1,448 non-zero exits.
5. **Argument handling.**
   - Accept `timeout_s` as an alias of `timeout`; it appeared in 8 calls, and 40 times on `bash_output`.
   - When a timeout is over 600, the error says "use `background=true`" (27 such errors).
   - The description discourages wrapping commands in the shell's `timeout` (113 uses).
6. **Route file viewing to the file tools.** Add concrete examples to the `bash` description: "`cat`/`sed -n`/`head`
   on a file → `read` with `offset`/`limit`; `grep -rn`/`rg`/`find` → `grep`/`glob`". Because 85% of this traffic is
   DeepSeek Flash, check whether its provider prompt or tool presentation steers it to the shell, and add a
   model-family note in the agent prompt if one exists. Measure again afterwards; do not block or rewrite commands.

### B. File tools: `read`, `grep`, `glob`, `edit`, `write`, `patch`

7. **`read` clips at line boundaries and reports what it showed.** Today a clipped whole-file read drops the middle
   and still ends `[lines 1–2000 of 2032]` (200 clipped reads; 60 immediately re-read). Instead, cut after the last
   whole line that fits and end with `[lines 1–344 of 2032; continue at offset=345]`.
8. **Image size for `read`.** Add `max_dim` to `read`; six calls already pass it, and today it is silently ignored.
   Downscale images to a default maximum side of 1200 px, the same as item 23. The result says the original and sent
   size. Evidence: 2,591 image reads, 650 MB, max 13.5 MB per image.
9. **Identical re-reads.** When a call repeats an identical read of an unchanged file (same version and range) and
   that earlier result is still in the live context (not compacted), return a short line instead of the content:
   `unchanged since your read at call N (version X); content omitted`. Any doubt about whether it is still in
   context means the full content is returned. Evidence: 1,416 identical reads (4.3 MB), 1,057 within 60 s; one
   session read the same file 499 times.
10. **`grep` output.**
    - When `path` is one file, print one `[file: path]` header and then `line:text` rows. 63% of results are
        single-file, and the repeated prefixes cost 1.46 MB.
    - When a pattern matches every line (`^`, `.*`, empty), return the hint "this matches every line; use `read`".
        The pattern `^` was used 214 times for 2.27 MB, 20% of grep bytes.
    - Add an `output: "files"` mode that lists matching files only, and a `"count"` mode.
11. **Install ripgrep.** All 3,978 greps used the Python fallback, with a p99 of 3.1 s, a max of 17.1 s and a 20 s
    kill. Add `rg` to `install.sh`/`nexus doctor` and report its absence at Core startup.
12. **`glob` brace expansion.** Expand `{a,b}` patterns (10 of 11 returned nothing) and make `dir/**` match files
    under `dir`. 29% of glob calls returned no matches.
13. **Near-miss context for `edit` and `patch`.**
    - When `old_string` is not found, or a patch hunk's context is not found, show the closest current lines of the
      file in `read` format, bounded to about 50 lines.
    - When a match is ambiguous, list the line numbers of each occurrence.
    - Evidence: 177 failures. 52 of the 110 patch failures and 26 of the 67 edit failures went to bash `grep`/`sed`
      to look, and 35 patches were retried blind.
14. **Edit results carry the new version.** Every successful `edit` or `patch` result ends with `version now <v>`
    for each file it changed, so a following line-range edit needs no re-read. Allow a `version`+`lines` replacement
    that covers an overlong line completely: 7 of the 125 line-range edits were refused for a line over 2,000
    characters.
15. **Writable scratch.** Allow `write`, `edit` and `patch` under the system temp directory (`/tmp` and `$TMPDIR`).
    `bash` can already write there, so the refusal adds no safety and cost 80 failed calls plus recovery. For other
    paths outside the workspace, the error names the way out: `change_session_directory`, `worktree`, or a
    permission rule. Evidence: 184 refusals and about 120 recovery calls.
16. **Foreign argument names.**
    - Accept the common aliases `file_text` → `content`, `input` → `patch`, `new_str` → `new_string`. These caused
        14 hard failures that threw away the whole payload.
    - Reject unknown keys with "accepted keys are …" instead of ignoring them. For example, 37 greps passed
        `offset`/`limit` and silently got the full result.
17. **`ls` compatibility shim.** Frozen older sessions still list the retired `ls` tool (8 failed calls). Map it to
    `read`'s directory listing.

### C. Web and browser tools

18. **`web_fetch` empty pages.** When a page has no readable content, say "probably rendered by JavaScript or not
    HTML; try `firecrawl` (scrape) or the browser". Evidence: 11 of 109 calls; only 3 then switched to Firecrawl.
19. **`web_search` failures.** Name the failure class (connection, timeout, HTTP status, bad response) instead of
    "the search request failed" (9 of 13 errors).
20. **`firecrawl` paging.** For an offset past the end, say "the page has N lines; start at offset 1".
21. **Readable `browser_exec` errors.** Put a one-line summary before the wrapped traceback, e.g.
    `SyntaxError: 'await' outside function (line 3)` or `JavaScript error: …`. Inside the wrapper, keep the untrusted
    boundary. Add the hints that the classified errors call for:
    - top-level `await` is not available, and the helpers are synchronous (45 `SyntaxError`, 12 "can't be awaited");
    - `js()` takes JavaScript and returns a Python value (67 JS evaluation failures, `JSON`/`.slice` name errors).

    Also state in the description which helpers are synchronous.
22. **Screenshot capture timeouts.** After `Page.captureScreenshot timed out`, return a recovery hint: "the page may
    be busy; retry once with `full=false`". Lower the capture deadline from 120 s to 30 s. Evidence: 17 errors and
    120 s outliers.
23. **Screenshot default size 1200 px** (down from 1800). `max_dim` up to 1800 stays available when detail matters.
    This saves about 34% of image tokens across 934 screenshots. Use the same default for `read` images (item 8).

### D. Control and other tools

24. **`change_session_directory` does not re-send identical instructions.** If the destination's `AGENTS.md` is
    identical to one already delivered and still in the live context, the result says "AGENTS.md for X is unchanged
    and already in context (delivered at …)". After compaction, or when it changed, deliver it in full. Evidence: 32
    repeats, 267k chars; one session got 7 repeats totalling 122k.
25. **Sub agent reports.**
    - Add to the build, scout and quick prompts: "keep the report under about 4,000 characters; put long tables or
        listings in a file, or `share` them (plan 73), and say where".
    - Keep the size footer. 2.4% of reports were over 10k, and in the heaviest parent, reports made up 60% of its
        stored conversation.
    - Half of a sample of follow-ups were corrections, so the prompt also says to state explicitly what was not
        done.
26. **`ask`.** Put the 100-character label limit and the per-option `preview` in the schema descriptions themselves,
    and include an example. Evidence: 17 label-length errors and 2 `preview` placements in the wrong spot. Each cost
    one round trip.
27. **`worktree`.** `create` without `path` uses a default sibling path derived from the branch, e.g.
    `../<repo>-<branch>`. Evidence: 4 of 46 calls failed this way.
28. **`skill`.** When a resource is missing, list the skill's available resources in the error (9 errors).
29. **`message_session` from a fork.** Forks are refused (11 errors). The fork's tool description says it cannot
    message other sessions.

### E. Measurement

30. **One read-only report script.** Extend plan 72's `scripts/code-usage-report` into `scripts/tool-usage-report`
    (read-only SQLite against `$NEXUS10_HOME`). It covers the table above: per-tool calls, bytes, errors, exit
    status, clipping, identical re-reads, polls and image tokens. Rerun it two weeks after each batch lands and
    record the comparison here.

## Order

```mermaid
flowchart TD
  A[Batch 1: errors and hints<br/>13 15 16 17 18 19 20 21 22 26 27 28] --> B[Batch 2: output size<br/>1 2 7 8 10 23 24]
  B --> C[Batch 3: new behavior<br/>3 4 9 12 14]
  C --> D[Batch 4: prompts and descriptions<br/>5 6 25 29 11]
  D --> E[30: measure again]
```

- **Batch 1** is low-risk error-message and validation work, spread across tools. Its items have disjoint owners
  and can run in parallel: file tools; web and browser tools; control tools.
- **Batch 2** has the largest byte savings.
- **Batch 3** changes behavior that older sessions may rely on. Each item needs tests for frozen schemas.
- **Batch 4** is description and prompt text. Write it last so it matches the behavior.

Each item lands with tests in the matching `nexus-core/tests/test_*` file and updates [docs/tools.md](../../docs/tools.md).
Gate: `nexus check`. Plan 72 also edits the `code` description and agent prompts, so Batch 4 coordinates with plan
72's items 5–6.

## Decisions and verification · 2026-12-12

[Decisions](../decisions.md): use 1200 px, permit both resolved scratch roots, continue reads in new sessions and fold
Cargo progress. Keep repeated file reads. New schemas and agent text apply only to new sessions.

Review revision (user decision 2026-12-12): line-range edits that cover a clipped long line are refused again;
`read` treats `offset`/`limit` of 0 or null as the defaults; `patch` applies at the first match and notes later ones.

- [x] 1–6. Foreground retrieval reuses the **bounded** tree-scoped job store: up to 1,000,000 decoded characters,
  explicitly reporting drops; no second finish notification. Waiting wakes on data, completion or steering. One cursor
  per job and reading session. An old definition without `wait` keeps replay. `timeout` already had a maximum and a
  background hint; no DeepSeek-specific shell directive was found, so examples live on the shared bash spec.
- [x] Additional user request: `code` can use `p = await bash(command="git status --short", capture=True)` and
  `p["output"]` without parsing display text. Same for `bash_output`; raw pages carry the job id, cursor, remaining
  and dropped lengths, exit status, signal and pipeline warning. No automatic calls or extra grants. Real Monty and
  scripted-provider tests cover 40,000 characters, a nonzero exit, recovery, denial and passing a path to `read`.
- [x] 7–8, 10–17. Contiguous read pages including directories; explicit partial rows, image scaling, search modes,
  brace expansion, error context, version chaining, scratch, aliases and frozen `ls`. `dir/**` already matched
  descendants in the walker. `doctor` already checked rg; installation via Cargo is opt-in (`NEXUS_INSTALL_RG=1`).
- [ ] 9 deferred by user. Measure exact repeats; never infer live delivery from the six-hex edit token.
- [x] 18–29. Recovery hints, capture deadline and image defaults, instruction deduplication with exact delivery
  checks, agent reports, question schema, sibling worktree names, resource and fork guidance. A browser diagnostic
  outside the fence is a fixed classification, never arbitrary page text. Missing proof or compaction sends full rules.
- [x] 30 report: `cd nexus-core && uv run python ../scripts/tool-usage-report --since 14`. Read-only, per direct
  call (not unique jobs). Text clipping/continuation and historical exit counts are heuristics. Repeats match
  session, requested path/range and result digest. Image estimates are pixels/750, not provider billing; missing
  decoders or blobs are unpriced. Keep plan 72's cell-specific report separately.
- [ ] After 2026-12-26: compare traffic, running polls, repeated reads and image estimates on comparable windows;
  no claim of production savings yet. No live model or browser session was used for validation.

Offline check following [75](../75-harness-lab.md) and [77](../77-task-continuity.md): before, `loop.py` jumped 335 → 416
(581 rows of 661). After, 1–576 then 577–664. Following returned offsets on all 220 Core Python files covered
71,193 numbered rows in 286 calls without gaps, including three visibly partial long rows. This measures coverage,
not model outcomes. The full `scripts/nexus check` run passed Core tests and Ruff, TUI tests and Clippy, then
stopped at pre-existing `cargo fmt --check` differences in the clean pinned TUI (`src/app.rs`, `tests/inline_pickers.rs`,
`tests/layout_tabs.rs`); later components not reached. Follow-up tests exercise capture recovery and log deletion.
