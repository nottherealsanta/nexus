# 92 — Codex: stop paying for the system prompt on every request

**Status: steps 1–3 and 5 landed 2026-12-19** (requested by the user, 2026-12-19). Step 4 was inspected: no client
edit needed. Open: the user's live smoke test and step 7 measurement after a Core restart.

Goal: Codex requests reuse the cached prefix up to the end of the previous request, as Claude, Copilot and DeepSeek
requests already do, so a long agent turn stops re-billing the ~3–4k-token system prompt on every step.

## 1. The problem

The user runs out of Codex quota much faster than expected. We compared how we call the ChatGPT Codex backend
(`nexus-core/nexus/llmhub/responses.py`) with Codex CLI (`references/codex/codex-rs/core/src/client.rs`) and omp
(`references/omp/packages/ai/src/providers/openai-codex/request-transformer.ts`).

### What differs on the wire

| | Where the system prompt goes | Source |
| --- | --- | --- |
| Nexus (`codex`) | top-level `"instructions"` field | `responses.py` `build_body` |
| Codex CLI | no `instructions` field at all: `build_responses_request` splices a **developer message** (`BaseInstructionsFragment`, kind `model.base_instructions`, content-derived id) in front of `input` | `client.rs` ~1286–1309, `core/src/context/base_instructions.rs` |
| omp | `moveCodexInstructionsToInput` deletes `body.instructions` and prepends the same developer message, **unconditionally** (also outside "Responses Lite") | `request-transformer.ts` 381–394 and 519 |

Everything else in our body already matches (`store:false`, stream, `include: reasoning.encrypted_content`,
`prompt_cache_key`, `parallel_tool_calls:false`, tools as a top-level array, `tool_choice:auto`). The header part is
done: Codex now sends `session-id` (the cache key), `thread-id` and `x-client-request-id` (the session's own id)
instead of `session_id` (plan section 6).
The cache key is stable per session (`runtime.py` 3799: session id, or the parent's key for a fork).

### Evidence in `~/.nexus/nexus.db` (`turn_request`, last 3 days, read-only)

For consecutive requests in one session, `previous.input_tokens − this.cached_input_tokens` is how much of the previous
prefix the backend failed to reuse:

| Model | requests | mean gap | mean uncached input | mean growth per step |
| --- | ---: | ---: | ---: | ---: |
| `claude/claude-opus-5-5` | 1,341 | 48 | 1,536 | 1,487 |
| `copilot/gpt-6-luna` | 1,235 | 68 | 2,486 | 2,418 |
| `opencode/deepseek-v4.1-flash` | 8,567 | 227 | 1,885 | 1,659 |
| **`codex/gpt-6.2-sol`** | 679 | **3,584** | **4,106** | **521** |

On Codex the gap is **the same number on almost every request of a session**: 2,904 on 263 of 264 requests in one
session, 3,913 on 438 of 439 in two others. Those sessions' system prompts are 12,847 and 17,833 characters, i.e.
about 2.9k and 3.9k tokens at 4.4–4.6 characters per token. Not the tools: the tool definitions are ~28k characters
(~7k tokens) in those snapshots and would not match. The gap does not depend on idle time (3.5k at < 10 s between
requests, 3.1k at 1–5 min), so it is not cache expiry or a cold miss.

So the backend appears to treat a top-level `instructions` field as outside the cacheable prefix: the model re-reads
it, and quota is charged for it, at the uncached rate on every request. The overall cache rate (95.6%) hides it
because the 70M cached tokens dwarf it, but about 2.5M of the 3.6M uncached Codex input tokens in 3 days (≈70%; the three
busiest sessions alone: 297×3,913 + 263×2,904 + 141×3,913) are this block. A typical turn is ~13 requests at ~100k tokens of context, so the block is paid ~13 times per turn.

**Estimated effect** (if cached input is billed at about a tenth of uncached, which is not known for ChatGPT plans):
the 796 requests cost ≈ 3.6M uncached + 6.5M cached-equivalent; removing ~2.5M uncached is ≈ −25% of billed input
tokens. If cached tokens count less than that against the quota the saving is larger; if more, smaller. Measure, do
not promise (step 7).

### What is not proven

1. That the backend really excludes `instructions` from the cache (versus another request field we also send, such as
   `include` or `reasoning`, that happens to scale with the agent). The size match with the system prompt makes
   instructions the strongest candidate; the probe in step 1 separates the possibilities.
2. That the backend accepts a request with no `instructions` field. The ChatGPT backend once rejected that; Codex CLI
   and omp send none today, which is why we expect it to work, but we have not tried it with our credentials.
3. Whether the developer message needs `internal_chat_message_metadata_passthrough` (the `model.base_instructions`
   kind) and an `id` to be treated as base instructions, or a plain developer message is enough.

## 2. Design

Codex only. `openai` (API key) and `grok` keep their top-level `instructions` (standard for those APIs, and their
cache behavior is not in question here).

### 2.1 New quirk

`ResponsesQuirks.instructions_in_input: bool = False`, set `True` for `codex` in `providers.py`. Document it next to
the other fields in `docs/llm-providers.md` ("What each quirk field does").

### 2.2 `build_body` in `llmhub/responses.py`

When the quirk is set and `req.instructions` is non-empty:

- do not put `instructions` in the body (outcome of step 1 may instead require `"instructions": ""`; keep a single
  constant for that decision);
- prepend one item to `input`, ahead of all conversation items:

  ```json
  {
    "id": "msg_<uuid5(text, uuid5(prompt_cache_key, 'oid'))>",
    "type": "message",
    "role": "developer",
    "content": [{"type": "input_text", "text": "<req.instructions verbatim>"}],
    "internal_chat_message_metadata_passthrough": {"content_item_kinds": ["model.base_instructions"]}
  }
  ```

  This is the shape omp produces and Codex CLI sends for ChatGPT (it strips the metadata only for non-OpenAI
  providers). Which of `id` and the metadata are kept is decided by step 1; the default is "exactly as omp".
- The item is a pure function of `(instructions, conversation_id)`, so repeated requests are byte-identical. No
  timestamps, no counters.
- Empty or missing instructions add no item.
- `input_items` is unchanged. The prefix lives in `build_body`, so every caller of `ResponsesProvider.body` gets it:
  turns, compaction (`runtime.py` ~3070 swaps instructions on the request), titles and Manager recaps.
- Tools stay a top-level array. The data does not point at tools; moving them (Codex "Responses Lite") is not part of
  this item.

### 2.3 Consumers of the body shape

| Consumer | Today | Needed |
| --- | --- | --- |
| `Runtime._context_parts` (`runtime.py` ~2947) | reads `body["instructions"]`, falls back to `snapshot["system_prompt"]` | The fallback already covers it, and `total = budget(body)` counts the developer item, so the partition still sums. Add a test with a codex body so this cannot rot. |
| `Runtime._draft_view` (`runtime.py` ~3012) | returns the body to clients, computes `parts` from `request.instructions` | No change; confirm neither client reads `draft["instructions"]` (a grep of both found only `snapshot.instructions` and `parts`). |
| `payloads.prepare_body` (`payloads.py` ~174) | stores `instructions` as its own content-addressed blob so it is stored once, not per request | Items in `input` are already stored one blob each (`tree(element)`), so the developer item dedups the same way. Add a test: two consecutive codex requests share the developer item's sha. |
| Inspector Requests tab (`docs/inspector.md` ~225: "parameters, instructions, each input item, tools") | has an Instructions section from `body.instructions` | Check how both clients render a codex request. The system prompt will appear as the first input item (role developer). If that reads as an ordinary message, label it "System prompt" in both clients by the `model.base_instructions` kind (UI change: TUI and Rune in the same change, parity skill, screenshots). If the Requests tab already renders `input` generically and shows the full text, document it and stop. |
| `counting.tool_history_tokens`, `budget` | scan `input` for tool items / estimate whole body | No change; the developer item is not a tool item. |
| Forks | share the parent's cache key and a copied snapshot, so same prefix | No change; add one assertion that a fork's first input item equals its parent's. |
| Mock provider (`mock/provider.py`) | its own `body` | No change. |

## 3. Steps

Each step lists what done looks like. Run focused tests first, then `nexus check` once (docs/development.md).

1. **Probe the live endpoint (needs the user's approval: spends Codex quota; ~150k tokens in total).**
   Add `scripts/codex-cache-probe` (read-only, standalone, no state written). Uses the real Codex credential through
   `nexus.llmhub.auth.codex` unchanged (a token refresh is the one possible write, as in normal use). For each
   variant, with a fresh `prompt_cache_key`, send 4 requests in sequence that append one short user/assistant exchange
   each time (like an agent loop), instructions = the real ~4k-token orchestrate system prompt, reasoning effort low,
   a one-line user task so output is a few tokens. Record per request `input_tokens`, `cached_tokens`, status and any
   error body. Variants:

   | | Shape | Tests |
   | --- | --- | --- |
   | V0 | today's body | reproduces the gap: expect `previous.input − cached ≈ instruction tokens` |
   | V1 | tiny instructions (20 chars), today's shape | control: gap should drop to ~0, proving it scales with the instructions, not the agent |
   | V2 | no `instructions`; plain developer message first | accepted? cached? |
   | V3 | no `instructions`; developer message with `id` + `model.base_instructions` metadata (omp shape) | accepted? cached? |
   | V4 | `"instructions": ""`; developer message as V3 | fallback if V2/V3 are rejected for a missing field |
   | V5 | V3 plus same message moved *after* a first user item | confirms position matters (only if V3 is not clean) |

   Pass: the first variant that is accepted and has `previous.input − cached ≤ 256` (cache granularity) on requests
   2–4. Output: a short table appended to this file (§5). If V0 does **not** reproduce the gap or V1 does not remove
   it, stop: the hypothesis is wrong and §1 gets rewritten before any code change.
2. **Quirk and body** (§2.1, §2.2) using the variant step 1 picked. Done: `build_body` output for codex matches the
   chosen shape; grok/openai bodies are byte-identical to before. ✅
3. **Tests** (`nexus-core/tests/test_responses.py` and neighbours): ✅
   - codex body has no `instructions` key (or `""` per step 1) and `input[0]` is exactly the developer item; the rest
     of `input` equals the current expectation shifted by one;
   - grok and `openai` quirks still emit top-level `instructions`, no developer item;
   - empty `instructions` adds no item;
   - determinism: two `build_body` calls on the same request are `==`; a different system prompt or conversation id
     changes only the item text/id;
   - the prefix is stable across steps: `body(request_n).input[:len(prev_input)] == body(request_{n-1}).input` for a
     growing conversation (the property the cache depends on, and the regression guard for this whole item);
   - `Runtime._context_parts` on a codex body: `instructions` equals the snapshot prompt estimate and the parts sum to
     the total;
   - `payloads.prepare_body`: the developer item's blob is shared across two requests;
   - a fork's `input[0]` equals its parent's.
4. **Inspector and drafts** (§2.3): confirm rendering in both clients; add the label only if needed, in TUI and Rune
   together with paired screenshots, then bump both pins in one Prime commit. Skip entirely if rendering is already
   clear. ✅ Inspected only: both clients render the Requests detail and draft records as generic text/JSON and
   neither reads `body["instructions"]` or `draft["instructions"]`; the developer item appears as the first input
   item (role `developer`) with the full text. No client edit.
5. **Docs**: ✅ `docs/llm-providers.md` (quirk table row for `codex` and field table; the Responses (codex) example body
   and the sentence on `instructions`; note that the Replay rules section is unchanged), `docs/inspector.md` line ~225
   if wording changes, `docs/porting-ledger.md` row (check whether old Nexus at `~/repos/nexus-old` sent top-level
   instructions to Codex; the row says "Codex receives the system prompt as the first developer input item instead of
   `instructions`, matching Codex CLI and omp, so the backend caches it", reason "quota use"), and `plans/README.md`
   row for this item. Cross-link from `plans/complete/89-token-efficiency.md` §1 (this is a Codex-only cost the baseline did
   not show because it is dominated by DeepSeek).
6. **Land**: one Prime commit on `main`, pushed (Core is in Prime, no component pin unless step 4 touched a client).
   Restart Core. Do not run `nexus migrate`; tests use a scratch `$NEXUS10_HOME`.
7. **Measure** (≥ 3 days after the restart, then one week): extend `scripts/token-usage-report` with the per-model
   "previous input − cached" line used in §1 (read-only SQL, so regression is visible for every provider). Target for
   `codex/*`: median gap ≤ 256 tokens and mean uncached input within 1 000 tokens of mean growth per step, as for
   Claude. Compare requests, uncached tokens and (if the Codex usage window is readable) quota consumed per request
   against §1. Record results in §5.

## 4. Risks and decisions

- **One-time cache miss.** The prefix changes, so the first request of a session that continues after the restart
  (within the cache lifetime) re-reads its whole context uncached (~100k tokens in a long session). Sessions idle for
  more than a few minutes had already lost the cache. Break-even is about 25 requests (4k saved per request), so a
  session with a long remaining life gains. **Decision (user, 2026-12-19): global switch** — there are no live Codex
  sessions, so no per-session flag in the frozen snapshot.
- **Behavior of the model.** Codex CLI and omp both send base instructions as a developer message, and the models are
  tuned to it, so we expect no change. Smoke test after landing: one real turn whose answer depends on a rule only
  stated in the system prompt and in `AGENTS.md`, using the user's approval from step 1.
- **Request prefix rule** (`AGENTS.md`): this changes the prefix once, between versions, not as a side effect of a tool
  call within a session; tool definitions are untouched.
- **Backend rejects a missing `instructions`.** Handled by V4 in step 1; if every variant fails we keep the current
  shape, file the finding, and look at `previous_response_id` over WebSocket as the other way to avoid re-sending the
  prefix (out of scope here).
- **One timeline.** The model still receives exactly the stored snapshot prompt; the UI shows it (draft view and
  inspector) as before, so nothing hidden is added.

## 5. Results

To fill in: step 1 probe table (per variant, per request: input, cached, gap, status), the variant chosen, and the
step 7 before/after numbers.

### Step 1 — live probe (2026-12-19)

Command (from `nexus-core`): `uv run python ../scripts/codex-cache-probe`. Model `codex/gpt-6.2-sol`, reasoning
effort `low`, system prompt 17,833 chars (~4,053 tokens) from a live `gpt-6.2-sol` session snapshot in
`~/.nexus/nexus.db` (read-only), fresh `prompt_cache_key`/`session_id` per variant, 4 sequential requests each
with one short user/assistant exchange appended. Gap = previous request's `input_tokens` − this request's
`cached_input_tokens`. V4/V5 were skipped because V2 and V3 were accepted and clean.

| Variant | Req | Status | Input | Cached | Gap | Output | Error |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| V0 (today's body) | 1 | 200 | 3923 | 0 | — | 5 | |
| V0 | 2 | 200 | 3937 | 0 | 3923 | 5 | |
| V0 | 3 | 200 | 3951 | 0 | 3937 | 5 | |
| V0 | 4 | 200 | 3965 | 0 | 3951 | 5 | |
| V1 (20-char instructions) | 1 | 200 | 23 | 0 | — | 5 | |
| V1 | 2 | 200 | 37 | 0 | 23 | 5 | |
| V1 | 3 | 200 | 51 | 0 | 37 | 5 | |
| V1 | 4 | 200 | 65 | 0 | 51 | 5 | |
| V2 (no `instructions`, plain developer) | 1 | 200 | 3923 | 0 | — | 5 | |
| V2 | 2 | 200 | 3937 | 3920 | 3 | 5 | |
| V2 | 3 | 200 | 3951 | 3934 | 3 | 5 | |
| V2 | 4 | 200 | 3965 | 3948 | 3 | 5 | |
| V3 (no `instructions`, omp developer) | 1 | 200 | 3923 | 0 | — | 5 | |
| V3 | 2 | 200 | 3937 | 3920 | 3 | 5 | |
| V3 | 3 | 200 | 3951 | 3934 | 3 | 5 | |
| V3 | 4 | 200 | 3965 | 3948 | 3 | 5 | |

**Result:** V0 reproduces the gap (3,923–3,951 tokens, i.e. the system-prompt-sized prefix is never cached); V1
confirms it scales with the instructions. The backend accepts requests with no `instructions` field (V2 and V3,
HTTP 200). Both pass with gap = 3 tokens on requests 2–4 (≤ 256); the `id` and `model.base_instructions` metadata
are not required for caching. **V3 (the omp shape) is chosen (user decision, 2026-12-19):** no `instructions` key,
leading developer message with `id` `msg_<uuid5(text, uuid5(prompt_cache_key, 'oid'))>` and the
`model.base_instructions` metadata, matching Codex CLI and omp.
Step 7 before/after numbers: to be filled after landing + measurement.

## 6. Not in this item (noticed while comparing, no evidence they matter yet)

- Sticky routing and metadata Codex CLI and omp send and we do not: replaying `x-codex-turn-state` within a turn,
  `x-codex-window-id`, an installation id, `client_metadata`. (`x-client-request-id` is now sent alongside `session-id`
  and `thread-id`.) They may help cache routing; check
  the step 7 numbers first, and only then add them (an `openai-beta` WebSocket path is a much larger item).
- `previous_response_id` incremental requests over WebSocket (Codex CLI, and omp on its WebSocket path): fewer bytes
  sent, not obviously fewer billed tokens.
- `grok` (`cli-chat-proxy`) uses the same top-level `instructions`; it has no usage rows locally, so check its
  cache-hit gap with the step 7 query if it is used more.
- Cost drivers that are ours rather than the wire: ~13 requests per turn with a mean context of ~100k, and the long
  sessions already covered by [89](complete/89-token-efficiency.md).
