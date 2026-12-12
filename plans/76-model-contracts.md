# 76. Make a model usable without pretending every model is equivalent

2026-12-12 · Proposal. Read [75](75-harness-lab.md) for the trial design. Goal: for any configured model, say what works, offer the narrowest useful alternative when it does not, and never silently change provider, authority or data destination.

## What the wire costs today

I serialized identical ordered `Tool.spec` tuples through Core's `chat`, `responses` (default `ResponsesQuirks()`) and `anthropic` `build_body` functions with origins ollama, openai and claude. Model `test`, empty instructions/messages; `counting.estimate_tokens` on the tools field. No inference. The same caveats as 75 apply, especially template/tokenizer and runtime controls.

| Candidate schema set | Chat | Responses | Messages | What is missing |
| --- | ---: | ---: | ---: | --- |
| Default twelve + two bash job tools | 3,572 | 3,557 | 3,592 | Not an actual full agent snapshot |
| read, grep, glob | 565 | 567 | 556 | No changes or question tool |
| Above + edit, ask | 1,469 | 1,449 | 1,554 | No test runner or file creation |
| Above + bash, bash_output, bash_kill (registry order) | 1,996 | 1,977 | 2,059 | No native patch/write, web or code; shell is still powerful |

Changing tool selection mattered much more than these wire differences. Even the eight-tool set saves ~44% on Chat. It is **not a security profile**: removing `write` while keeping unrestricted shell does not prevent writes. The next experiment must use real session snapshots including controls, project instructions, skills, browser and child catalog, measuring both bytes and actual usage where available. No estimate becomes a hard truth.

## 1. Describe compatibility before adapting anything

- In `nexus-core/nexus/llmhub`, add a pure resolver beside `providers.py` and `catalog.py`, not a second provider table. Take `ModelInfo`, resolved route from `make` (including Copilot dialect choice), adapter revision, server identity, provider quirks, operator restrictions and optional local observations. Return one revisioned record per effective route. Keep model IDs with slashes intact. No credentials or URL query strings in keys/logs.
- Record separately: input modalities, tool-result media, tool definition subset, streamed argument format, ability to return multiple calls, tool-result replay, reasoning continuity, structured outputs, usage fields, cache semantics, cancellation, advertised window, configured serving limit and output cap. Values are supported / unsupported / unknown, or numeric with units, provenance and observation date. Distinguish transport support from task proficiency. One successful call does not certify safe editing.
- Authority is independent: operator and project restrictions can narrow, never grant; a known incompatibility beats optimistic catalog data. Conflicts show both sources and a reason. Unknown must not silently disable today's working routes. For a new unverified endpoint, start with explicit text mode or user-chosen trial. Do not auto-send sensitive artifacts to test support. Existing snapshots missing the record use legacy behavior and a visible unknown state.
- Cache a bounded local result by provider, endpoint identity, actual served model revision or digest, adapter and template/parser versions where exposed. Invalidate on endpoint, version, digest, template, credential scope or capability change; mark stale when identity cannot be determined. No inference on listing, login, session open or refresh. Keep discovery errors distinct from lack of capability. Ollama currently uses `/api/tags` without a known serving window; use available model metadata as hints only. A trained maximum is not the running server limit.

**First patch boundary:** read-only report, tests and inspector/API diagnostics. `runtime.draft_context` and snapshot projection return the same route assessment. Additive optional fields, no new tool, no prefix change. Golden cases: absent catalog, offline cache, slash IDs, text-only, route switch, unknown prices, direct Claude versus historical SDK records, stale local digest. Redact before publishing diagnostics. Removing the projection must restore today's behavior.

## 2. Conformance lab, then an explicit connection test

For each row feed synthetic request/stream pairs through the real adapter, `Agent.request`, codec, event store and reconstructed next request. Assert meaning at the canonical boundary and bytes where required, not equal JSON across dialects.

| Scenario | Expected behavior |
| --- | --- |
| Unicode split across chunks, escaped quotes, multiline edits, empty object, null and omitted optional argument | One complete validated call or one clear error; no guessing missing paths |
| Two interleaved calls, duplicate IDs, missing finish event, truncated arguments | Bind by stable identity; never execute incomplete or ambiguous calls; deterministic result order |
| 429 before output, disconnect after first delta, partial signed thinking, cancelled tool | Existing retry/fallback rules only; never concatenate attempts or replay mutations |
| Unsupported combinator, optional field forced required, schema stripped by server | Compare accepted and rejected example arguments before/after lowering; refuse lossy conversion, validate original schema locally |
| Media in history then model switch; cache and usage absent | No silent media loss or invented charges; explain incompatibility before committing switch |
| Tool error, denial, nested `code` call, resumed conversation | Correct IDs, same permission path, no doubled result, unchanged frozen prefix |

Reuse `test_chat.py`, `test_responses.py`, `test_anthropic_schema.py`, `test_anthropic_stream_integrity.py`, `test_prefix_stability.py`, `test_providers_routing.py` and `test_retry.py`. Add a deterministic partition test over stream boundaries. Validate raw → canonical → provider replay, including malformed cases. Preserve provider-specific signed blocks, not a universal reasoning transformation.

Only later offer **Test connection** with explicit endpoint, synthetic content preview, maximum requests and charge warning. No user workspace, tools with effects, real files, project hooks, child models or fallback. One echo, one inert tool invocation with a nonce, one result replay; stop at first failure or cap. Separate opt-in generated image test. Record observations, not model text. Do not run without spend approval even for a nominally free service. No automatic registration of endpoints advertised by other tools.

## 3. Select a stable working mode

| Mode to test | Admission and surface | Honest failure path |
| --- | --- | --- |
| Discuss | Text generation, no executable tools. User supplies facts | Cannot inspect files or verify; never parse prose as a command |
| Inspect | Verified native tools; read/grep/glob scoped to a project | Missing access → explain and stop; no shell workaround |
| Edit existing | Inspect + edit/ask, existing files only, no test execution | Offer separate verification in a suitable session; mark unverified |
| Build focused | Native calls, eight-tool candidate above with explicit shell policy | Missing capability → user chooses a compatible agent/session, not hidden tool injection |
| Build full | Current effective agent including code, research and delegation where allowed | Preserve current path for general work; use as control |
| Visual or research | Explicit browser/search skills, media-compatible route or semantic snapshots | State which evidence could not be seen; never silently route screenshots elsewhere |

1. Prototype with existing agent definitions and tool grants before adding config. Reconcile auto-granted controls and `code` nested bindings; test actual effective names via `runtime.effective_tool_names`. Profile selection intersects grants and cannot raise privileges. Show exact omissions, projected headroom and least-cost compatible choices in the existing starting context and picker (78). User choice wins; no model preselected where Nexus has none.
2. Compile once in `Runtime._build_snapshot`, alongside `snapshot.py` records. Freeze mode revision, ordered tool descriptions, agent prompt and schema digest. No adaptive prompt edits on a normal turn. Store with versioned reader and legacy fallback; changes to availability checked at execution. If a new mode needs incompatible history, offer a new session or explicit handoff, not a rewritten transcript. A child fallback must fit the already-frozen envelope and authorized destination **before** invoking it; intersect with [65](65-auto-model-pick.md) eligibility before quota scoring. Never redirect a root or reroute after output.
3. For small contexts, compute estimated headroom = effective limit − prompt − tools − visible history − planned output − safety margin. Avoid double counting measured input. Show unknown when the limit is unknown. Test exact budgets at limit−1, limit, limit+1. If negative, propose fewer starting tools or explicit handoff; never trim instructions, bypass approval or discard a turn. Preserve existing handoff control, including disabled state.
4. Test one compact example per difficult operation against current prose separately from tool count. For repeated invalid arguments return the failed field, expected type and one valid bounded example in the visible tool result. Do not auto-correct destinations or execute suggested fixes. Keep `edit` freshness and atomicity. Compare exact edits versus versioned line ranges on repeated blocks, whitespace, CJK, stale reads and multi-file updates. [60](complete/60-edit-line-ranges.md) status predates current exposed schema; verify code, don't add a second range tool.
5. Compare frozen discovery through existing MCP search/call versus a long upfront list. Keep schema handles bound to server and version, revalidate at call, and make discovery results visible. Test `code` filtering vs direct calls on high-volume outputs **and** simple single reads. Count hidden nested traffic in costs and permission checks. Do not extend Monty into an unrestricted local Python runtime.

## 4. Expand only with evidence

First qualify the three existing wire builders and CLI-owned workers as distinct paths. Then trial an explicitly configured private Chat-compatible endpoint (vLLM or llama.cpp) against the same contract; do not assume compatibility from a `/v1` suffix. Require fixed origin, isolated credentials, supported TLS policy, per-route timeouts, safe redirect handling and no cross-origin fallback. Add a native adapter only when fixtures demonstrate missing semantics; document transport, auth, streaming, replay, cancellation, redaction, limits and failure fixtures in [providers](../docs/llm-providers.md), [models](../docs/models.md) and [stream events](../docs/stream-events.md). A text-only lane is better than a falsely advertised agent.

Use 75's paired gates per mode. Add time to first valid call, malformed/abandoned calls, repairs per solve, prefix cache hit where measured and verified solves per 10k input tokens. Stratify by model revision, quantization, serving window and task. If only cost improves and solves drop outside tolerance, keep the full default. Roll back new selection for new sessions; keep old snapshots executable with current denials applied.

**Research:** [vLLM tool calling](https://docs.vllm.ai/en/latest/features/tool_calling/) documents model-specific parsers/templates; [Transformers](https://huggingface.co/docs/transformers/en/chat_extras) distinguishes object and string call representations. [Aider edit formats](https://aider.chat/docs/more/edit-formats.html) motivates model-specific editing trials. [SWE-agent](https://arxiv.org/abs/2405.15793) motivates treating tool design as a controlled variable. [Anthropic advanced tool use](https://www.anthropic.com/engineering/advanced-tool-use) and [code execution with MCP](https://www.anthropic.com/engineering/code-execution-with-mcp) motivate testing discovery, examples and local filtering; their reported gains are not Nexus estimates.
