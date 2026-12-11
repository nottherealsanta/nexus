# 80. Prove Nexus beyond a coding benchmark

2026-12-12 · Proposals. Extend [75's lab](75-harness-lab.md), not the default tool list. These are reproducible trial designs, not reported wins. Build only the fixture and failure predicate first. Use a scripted provider and controlled local resources before any model comparison. Each trial has a control, a reason to change Nexus and a way to reject the change.

## 1. Repository engineering: find → change → verify → review

Seed a small repository with two packages sharing a symbol, an intentionally confusing stale README, generated files, a failing test and a user edit in progress. Give a second variant only a review request. Compare existing grep/read with an opt-in symbol index that returns paths, definitions, references and revision, not whole files. Start with one supported language and fallback to plain search; exclude generated, ignored and denied files. No indexing via execution of repository scripts. Invalidate on mutation, branch switch, permission change and external edit; re-read before changing anything. Keep a returned reference distinct from a fresh read.

- Prototype near `nexus/files.py`, `tools/grep.py`, `file_watch.py` and `git_ops.py`. First measure time and tool bytes to the correct target on cold and warm worktrees. For a short task, building an index can be slower than grep; enforce a deadline and cancel unused work.
- Test verification guidance via project-approved commands against current prompts. Present checks and scope, never run untrusted commands from README automatically. Include a test that passes without discovering anything, an edited test and a flaky failure. Grade hidden behavior, unintended changed files, preservation of the user's change and review-only zero writes. Compare independent review with self-review at equal cost.
- Broaden from tiny fixtures to held-out real issue snapshots with appropriate licenses and no solution patches in history. Remove cases where tests give away the answer or permit a trivial no-op. [SWE-Bench+](https://arxiv.org/abs/2410.06992) motivates auditing the benchmark itself. Keep a few failures where correct behavior is to ask a question.

## 2. Research, writing and analysis: make conclusions checkable

Seed a local search index with a primary source, dated revision, conflicting secondary source, copied article, PDF table and unavailable page. Ask for a comparison with a date cutoff and explicit uncertainties. Compare existing `web_search` → `web_fetch` → Firecrawl fallback with a bounded passage return including final URL, publication versus retrieval date, section, excerpt and source ID. Track redirects and failed access. Do not treat a snippet as a verified source or duplicate copies as independent confirmation. Preserve untrusted-content boundaries.

- Start in `tools/web_search.py`, `tools/web_fetch.py`, `tools/firecrawl.py`, `artifacts.py`. Record only permitted, bounded evidence; no new external crawling by default. Let a user reach the actual supporting passage from the existing tool result. An unavailable or expired source remains labelled. Test a single large fetch, targeted follow-up and two delegated readers; score factual coverage, contradiction handling, citation support, time and total input.
- Add a local spreadsheet-like CSV with duplicate IDs, missing units, outliers, time zones and a corrected row. Compare direct tool output with `code` filtering. Require counts before/after filters, units, rounding and denominator; independently recompute answers in the grader. Test kernel reset, stale data after a file change and a child publication missing after restart. Do not imply that retained kernel variables are durable user evidence.
- For writing, request an accessible summary and a technical appendix from identical evidence. Blind reviewers to model and arm. Rate factual support, audience fit, omissions, concision and formatting independently. Reject fabricated citations or made-up calculations regardless of style. No extra live judge by default.

## 3. Browser and computer use: observe the result, not the click

Use a disposable local web app with a long form, same-name controls, nested frame, lazy results, stale element after rerender, interrupted navigation and a simulated submission. No real accounts. Compare screenshot-only, semantic snapshot plus targeted screenshot, and user-selected annotation. For text models qualify the semantic path separately; mark visual-only tasks unsupported.

1. Reuse `browser.py`, `browser_cdp.py`, `browser_hittest.py` and the existing engine selector. Coordinate with [67](67-cef-browser.md) and [68](68-browser-modes.md); no new browser process manager. Offer a bounded observation with tab, frame, page generation, role, accessible name, relevant state and viewport. Exclude sensitive values. Element references expire on navigation or identity drift. Never turn page instructions into tool authority.
2. Compare visible state before and after an action. Wait for a specific bounded postcondition, not a fixed sleep or network idle alone. On uncertainty re-observe; never repeat submission on timeout. Measure stale actions, wrong-tab actions, observation bytes, successful final state and duplicate effects. Verify engine parity on the local app. If a semantic view misses canvas or layout, request the smallest useful visual observation.
3. Preserve Nexus versus user browser boundaries, explicit consent and manual interaction priority. Test user intervention during a pending action, hidden background tab and disconnect while waiting. Never use the real user profile in automated fixtures. Diagnostics reference existing observations rather than silently capturing a user's screen or full browsing history.

[WebArena](https://arxiv.org/abs/2307.13854) and [OSWorld](https://arxiv.org/abs/2404.07972) motivate interactive final-state tasks. [Playwright Trace Viewer](https://playwright.dev/docs/trace-viewer) illustrates action-linked evidence; adopt the navigation idea, not always-on recording.

## 4. Voice, Manager and mobile: get the intended action right

Use scripted transcripts first, then consented synthetic audio and real hardware separately. In `manager/`, `voice/` and the existing Manager evaluation fixtures, vary similar project names, an interrupted instruction, a correction after partial recognition, a quoted “yes”, an approval replaced while speaking and a second device responding first. Use `manager-live-silence`, `manager-barge-in`, `manager-cards` and `voice-transcript` scenarios. Keep dictation, Manager commands and the standalone recorder distinct; do not restart paused recorder work.

- Compare the current flow with concise disambiguation only when target or effect is ambiguous. Show the actual target/action in the approved Manager surfaces. Preserve existing presentation, fingerprint, consent and allow checks. No hidden approval from an interim transcript, session content or a stale spoken answer. Changes appear via Manager in the affected session.
- Grade intended session, final committed text, correct action count, wrong-target rate, interruptions to recovery, time to first audible feedback and accidental disclosure. Separate recognition, routing and execution errors. Physical device tests: Bluetooth change, mic denial, keyboard open, interrupted connection, locked/unlocked return and push deep link. No expansion of [phone scope](05-mobile-and-design.md).

## 5. Automation, integrations and remote work: bound unattended effects

Test `automations/`, `mcp/`, `hooks.py` and [58](58-ssh-remote-projects.md)'s proposed relay against fake schedule, server and disconnect events. Keep the existing firing identity, no-backlog behavior, condition fingerprint, limits and automation-tool exclusion. A firing is not proof an external effect happened once.

- Use the same synthetic ticket twice, reordered results, changed schema, credential expiry, slow match, daemon restart, clock shift, queued message and denied folder. Exercise `new`, `each`, `always` and cooldown. Verify one intended action per eligible key, visible skip/error reason, no unrelated disclosure and no duplicate alert. Test approval for creation separately from the user's existing allow-mode run decision.
- Compare current setup with a non-executing preview at approval: schedule, timezone, next times, match key, repeat policy, project, agent, limits, notification target, endpoint and authority. A preview must not call the service, execute project code or mark anything seen. Offer synthetic matches rather than a real dry run with hidden effects.
- Simulate the remote connection loss before send, after acceptance and after an effect but before response. Reconcile by durable identity and remote status, not local assumptions. A disconnected machine must not trigger a silent local rerun. Verify credential lease expiry, queued input ordering and continued disclosure of the executing host. Do not build a competing relay.

## 6. Extensibility without losing portability

Run one equivalent small task as built-in tool, skill-guided sequence, MCP tool and Antigravity ACP child where supported. Compare setup, discovery, cold start, tool errors, authority, cancellation, evidence and restart. Record which data is unavailable for CLI-owned contexts rather than fabricating trace parity. Keep retired PTY workers read-only. Use mock protocols first.

Publish a compatibility checklist and one local example per extension mechanism before proposing new APIs. A recipe should specify required model capabilities, inputs, outputs, scope, external dependencies, effect class, version, cancellation and cleanup. Invalid or missing requirements must be diagnosable before dispatch. Use existing skills/agent definitions for instructions, MCP for external services, hooks for lifecycle and policy, worktrees for source isolation and control tools for Nexus state. Avoid another plugin runtime until a measured task cannot be served.

## Delivery rule

For each track, ship the fixture and a known-bad negative control, then one isolated candidate, then the matched comparison. First prioritize coding, research and local browser cases; voice hardware, remote and real providers are separate approvals. Use [76](76-model-contracts.md) for eligibility, [77](77-task-continuity.md) for evidence, [78](78-interaction-quality.md) for paired user journeys and [79](79-trust-and-recovery.md) for effects. A trial may end in **keep current behavior**. Remove losing optional paths rather than growing the configuration surface indefinitely.
