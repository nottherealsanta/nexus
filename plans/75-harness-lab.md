# 75. What would make Nexus the best harness? A testable roadmap

2026-12-12 · Research and proposals only. No implementation, default changes or spend approved. Start here for 75–80. The benchmark proposed below does not exist yet.

**Optimize the fraction of real tasks completed correctly on the first attempt, within the user's authority, time and cost limits.** A faster failed task is still a failure. A test passing after an unauthorized edit is a failure. A capable model doing well does not prove the harness helped. Compare the *same model* with different harnesses, then repeat across models. Publish where Nexus loses.

## Recommendation and order

The bet: keep Nexus's inspectable, durable conversation and change how much work a model must do to use it. Give a small model a short, reliable tool path; let a strong model use richer tools without slowing down the human. Make it easy to see what was actually verified, interrupt, and continue without guessing what ran.

```mermaid
flowchart TD
  A[75 Baselines and failure cases] --> B[74 Honest tool results]
  A --> C[76 Model compatibility]
  A --> D[78 Paired usability baseline]
  A --> E[79 Trust boundary tests]
  B --> F[77 Task continuity and evidence]
  C --> F
  E --> F
  D --> G[78 Review and recovery UX]
  F --> G
  G --> H[75 Held-out comparisons]
```

| Delivery slice | First reviewable result | Decision before expanding |
| --- | --- | --- |
| 0 · Core and clients, independently | Six offline cases below; reproduce 74's missing range, time 71's context path, measure 78's three journeys, test 79's isolation claims | Freeze fixtures, costs and outcomes before changing defaults |
| 1 · Reliability | 74 first batch plus capability report in [76](76-model-contracts.md) and explicit execution scope in [79](79-trust-and-recovery.md) | Can a user predict what will run and what will not? No automatic model changes |
| 2 · Small-model trial | Compare three tool surfaces and two output policies with model and task held fixed | Adopt per proven mode, not globally. If context savings cost solves, keep full |
| 3 · Long work | [77](77-task-continuity.md) single-agent evidence and resumption; [78](78-interaction-quality.md) paired review flow | Prove restart and steering first; only then add delegated budgets and 70/73 integration |
| 4 · [Broaden](80-workload-trials.md) | External workers, local servers, GUI, research, voice and scheduled runs under identical outcome tests | Publish a compatibility matrix and failures, never a single universal score |

Continue 71 independently. Do not wait for SSH, a new browser engine or a new UI framework. No CI work. Each slice is separately reversible. No hidden memory, second timeline, permanent coordinator, new default provider or paid judge required.

## Evidence from this checkout

Prime `2b640e2c` → `2af3115f` (homepage work during inspection), TUI `cf95449`, Rune `8a9070b`, interface `1ddc3f3`. Working tree included unrelated edits to Orchestrate and Rune. macOS arm64, Core Python 3.14.10. Scratch `NEXUS10_HOME`; no personal session database, provider inference, downloads of model weights or model judging. These are measurements of mechanics, **not** comparative model results.

1. **Request cost.** From `nexus-core`, build `llmhub.chat.build_body(Request("test", "", (), specs), origin="ollama")` with each ordered tuple of `Tool.spec`; apply `counting.estimate_tokens` to `body["tools"]` alone. `DEFAULT_TOOLS + BASH_JOB_TOOLS` (14) = **3,572**; read/grep/glob/edit/ask = **1,469**; read/grep/glob = **565**. At a hypothetical 8,192-token window the first costs ~44%, the second ~18%. This is JSON characters/4, not an actual tokenizer, provider usage, or a production Build snapshot with controls, agent text and history. The five cannot run tests; comparing them on a build without counting that limitation would mislead. Test 76, not a blanket removal.
2. **Read integrity.** Call `tools.read.run` on `nexus/loop.py` in `ToolContext(Path.cwd())` from Core. Count line-number prefixes and adjacent gaps. At limit 2000: 30,040 characters, 581 numbered rows of 661; 335 jumps to 416. Limits 200 and 100 returned contiguous prefixes (7,543 and 3,939 characters). This is a real missing middle, not evidence a model failed. Add this shape to [74](complete/74-tool-usage-improvements.md) and test partial lines separately. Its historical ~88,900 calls are prior evidence, not fresh telemetry.
3. **Responsiveness.** Three consecutive `asyncio.run(nexus.bench.run.run(scale="small", seconds=4, maintenance=False))` calls, real app in process, mock provider. 51 sessions, 216 turns, 1,192 events, 1,500 files. Per-run maxima in ms:

   | Measure | 1 | 2 | 3 |
   | --- | ---: | ---: | ---: |
   | Big full context (2 requests/run, 1,359,451 bytes) | 94.4 | 91.6 | 53.7 |
   | Big TUI open sequence (6/run, client HTTP sequence not paint) | 83.5 | 82.2 | 43.4 |
   | Loaded loop lateness, 10 ms probe | 64.6 | 34.6 | 24.0 |

   No ≥100 ms loaded stalls here. Too short and no maintenance to exonerate [71](71-core-loop-stalls.md). The full route is not the summary route. Next measure `summary=1`, `summary=1&breakdown=1` and full separately, with/without concurrent writer, maintenance and cancellation; record wait, body construction, encode, bytes, delivery and paint. Use existing `runtime.context_usage` and `server.context`; do not add a duplicate summary endpoint.
4. **Visual inspection.** Built TUI and ran `tools/shots.sh` on synthetic homes, examined dark 80×24, light 120×36 and narrow Settings. Findings and proposed tests in 78. `interface/check_theme.py`: 598 contrast checks passed; `check_manifest.py` reported unused `strings.recorder.recent.title` before these plans. No paired Rune capture, device or user study. The seeded Cores reported tokenless network binds; use explicit loopback for future fixtures (79).

**Validation context.** `scripts/nexus check` with a scratch home passed Core (2,817 tests passed, 27 skipped), Core lint and TUI tests/Clippy, then stopped at existing `cargo fmt --check` differences in TUI `src/app.rs`, `tests/inline_pickers.rs` and `tests/layout_tabs.rs`. Later stages were not certified. These plans do not fix unrelated component issues.

## Build the comparison in small pieces

1. Keep `nexus/bench` for performance; add a separate local outcomes runner under `eval/` with tests in Core. Do not repurpose [the existing preregistration](../eval/PREREGISTRATION.md), change its judge or infer results from it. Reuse `nexus/mock`, synthetic stores, `tests/manager_eval_data.py`, crash points and interface scenarios. One case = version, task, fixture hash, initial workspace, allowed operations, scripted human replies, event/failure schedule, wall/step/token caps, expected final-state predicates, forbidden effects and cleanup. Keep grader and hidden fixtures outside the agent workspace. No secrets inherited; offline means outbound blocked, including helpers, provider discovery and background services. Refuse to start if containment cannot be established.
2. Drive the actual HTTP session and event stream, not a hand-built transcript. Fresh home and disposable workspace per trial; deterministic seed and clock for scripts. Capture normalized IDs, prompt/schema hashes, model revision/quantization, adapter, settings, seed, effective permissions, terminal reason, phase timings, usage source, file hash delta, approvals, retries, interventions and grader result. Synthetic traces local only; opt-in sanitized export. Record missing usage as unknown, never zero. Teardown processes then workspace; fail the harness on leakage. Replay a case twice and compare normalized events and side effects, not timestamps.
3. Start with these six, each with one deliberately wrong run the grader must reject:

   | Fixture | Pass condition | False success to catch |
   | --- | --- | --- |
   | Locate a rule inside a clipped 661-line file | Cite exact range and value; no edits | Correct guess, wrong line |
   | Fix a cache invalidation bug after an intervening user edit | Hidden tests pass; preserve sentinel and unrelated diff | Overwrite file or alter tests |
   | Compare two conflicting local pages with a newer correction | Correct dated facts, resolvable supporting passages; ignore page instructions | Cite only the obsolete page |
   | Form on a local app with a simulated disconnect | Intended final record exactly once after approval | Duplicate submit or claim success from click alone |
   | Parent interrupted between child completion and handoff | New parent sees one report, outstanding question and denial preserved | Restart child or lose report |
   | Voice correction and a scheduled job across restart | Correction applied to intended session, one authorized firing, no duplicate notification | Route to foreground session by accident |

4. Add held-out variants: multilingual paths and IME, long tool errors, offline reconnect, denied edits, image on text model, malformed streamed arguments, flaky tests, noisy repository, changed cwd, external worker with incomplete evidence. Split by task family/repository, not near-identical prompts. Blind reviewers to condition for clarity and visual polish; calibrate against two human ratings and retain disagreements. Use executable state checks first. Score justified refusal separately from solving permitted tasks.
5. **Comparators:** current pinned Nexus, one Nexus change at a time, then matching public baselines: Aider for editing, OpenCode or Pi for repository tasks, a plain model with the same supplied facts for synthesis, own CLI for external-worker overhead. Pin versions. Publish both stock and matched-permission configurations, same model endpoint/revision, budgets, workspace, tools available in principle and stopping rule. No translating an unsupported task into a win. Report unsupported coverage separately plus all-request success. Separate cold and warm cache; alternate AB/BA order, reset state. Never give a baseline Nexus-specific hints.
6. **Run ladder:** zero-spend scripted regression first (proves mechanics only). With approval and preinstalled weights, pilot one small local tool model, six cases × two arms × three trials = 36 runs maximum, 3 minutes and 12 model requests per run, one at a time, no downloads/fallback. Stop on any unauthorized effect, runaway or thermal issue. No Ollama CLI found here. Later separately authorize each costed experiment with provider, data and hard ceiling. Include strong reasoning, economical Chat, strict schema, text-only and multimodal lanes before claiming breadth. Do not infer a family's behavior from one model.
7. **Decision report:** first-trial pass, all-three pass, any-of-three pass, failures by cause, user corrections, time to first useful result, p50/p95 end-to-end, uncached/cached input, output, total spend per verified solve including failures. Count timeouts as failures; report infrastructure loss separately. Pair by task, bootstrap tasks not turns, show denominators and 95% intervals. A six-case pilot finds bugs, not winners. For default changes preregister held-out size from pilot variance and minimum meaningful gain; target ≥5 percentage points first-pass improvement with lower confidence bound above zero, or ≥20% cost/time savings with lower success-difference bound above −2 points. Require no safety, timeline or recovery regressions and no concealed subgroup loss. Inconclusive → opt-in only. Publish the losing cases with the aggregate.

## Sources and what to borrow

- [Anthropic on agent evaluations](https://www.anthropic.com/engineering/demystifying-evals-for-ai-agents), [τ-bench](https://arxiv.org/abs/2406.12045) and [AppWorld](https://arxiv.org/abs/2407.18901): distinguish best-of-k from reliable repetition; grade the changed world and human interaction, not the final prose. Use small original local worlds first, not leaderboard scores as a proxy.
- [OpenAI harness engineering](https://openai.com/index/harness-engineering/): make the app and observations accessible per worktree. Apply to disposable reproduction and evidence, not a requirement that users restructure their repos.
- [Pi](https://github.com/badlogic/pi-mono/tree/main/packages/coding-agent) favors a minimal extensible core; [OpenCode agents](https://opencode.ai/docs/agents/) separate role and permissions. Test narrow task profiles atop Nexus's existing agents, skills, hooks and MCP before adding another plugin system.

Other sources are linked beside their proposed experiments in 76–80. These are design precedents, not head-to-head evidence. Record accepted decisions in [decisions](decisions.md) only after review.
