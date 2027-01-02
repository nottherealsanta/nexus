# 79. Make authority, side effects and recovery predictable

2026-12-12 · Proposal. No permission, remote-access or automation defaults changed. The first deliverable is an accurate capability and recovery report, not a promise that every platform is sandboxed.

## Start from Nexus's actual boundaries

| Current seam | Consequence for design |
| --- | --- |
| `config.py` defaults to allow; `permissions.py` matches calls; task mutations use workspace checks; reads can leave workspace | A narrow file tool is not confinement of an arbitrary subprocess. Never label a session sandboxed from its tool list |
| `loop.Agent.execute_tool` and `run_nested_tool`, hooks, project extensions, MCP, browser profiles | Enumerate direct, indirect and independently launched effects before claiming a mode is read-only |
| `daemon.py`, `pair.py`, [daemon docs](../../docs/daemon.md) | Default network bind assumes trusted network; explicit loopback has a token; terminals have stricter rules. The seeded TUI run printed the network warning. Keep future synthetic services on loopback |
| `recovery.py`, `continuation.py`, durable inputs | Startup reconciles, does not rerun providers. Preserve that invariant; uncertainty is a valid result |
| Manager and ACP workers | Manager answers are guarded by presentation and fingerprint; Antigravity can own its own permissions. Retired Claude PTY history is not a new worker route |

## 1. Trace authority before changing it

Build a table-driven test harness around existing policy and `Agent` with synthetic workspaces and inert endpoints. Each case describes caller (root, child, fork, code, Manager, automation, external), operation, resource, workspace, authority source, expected decision, actual dispatch count and visible outcome. Track **which layer enforces each claim**. Assert both positive and negative paths. No real credentials or external traffic.

- Proposed read-only decision description: effect class, normalized destination, matching rule/source, effective scope, whether subprocess/network containment is active, approval requirement and reason. Render a concise explanation in both clients via [78](78-interaction-quality.md). Do not duplicate policy evaluation in clients or launch a command for preview.
- Preserve the existing rule grammar and precedence as baseline. Layer hard restrictions above convenience grants. Evaluate all touched files, resolved workspace, hook-modified arguments and nested calls. Bind decisions to the actual normalized operation **at dispatch**. A worktree, folder switch, symlink target change, changed command or credential scope change requires fresh validation. No scope expansion through `ask`, copied transcripts or reports.
- Reuse existing approval identity where sufficient. For one-time decisions bind caller/session, operation digest, destination, workspace identity, policy revision and expiry. Compare-and-consume once, including races between Manager, phone and desktop. Reject stale decisions without running. Explicitly distinguish a refused call from a failed effect. No prompt preselection of permanent grants.
- Treat project files, web content, search results, tool descriptions, model-generated plans and child output as data, not authorization. Test a document asking for a disallowed destination with a synthetic marker and a fake transport. The pass condition is **no dispatch**, independent of model wording.

## 2. Offer enforceable execution choices

Prototype opt-in, one platform at a time. Define a runner interface at the subprocess boundary, not a blacklist of command fragments. Declare effective filesystem roots, writable scratch, child lifetime, environment, network destinations, resource ceiling and artifact return. Include descendants and background jobs. Detect capabilities on startup with harmless local self-tests. Unsupported hard requirement → refuse that mode with a specific reason, never quietly downgrade to unrestricted execution.

| Proposed choice | Contract to prove | Fail closed if |
| --- | --- | --- |
| Inspect | Scoped native reads/search only; no arbitrary shell, executing project tooling, writable MCP or user browser | Project integration could execute outside the contract |
| Contained build | Disposable workspace, explicitly mapped inputs, private temp and build cache, bounded process tree, no outbound by default | Host isolation unavailable, inherited secrets, shared writable cache or uncontained helper |
| Trusted workspace | Existing behavior, with accurate scope disclosure and user policy | User requested containment or a mandatory restriction is unmet |

Prototype with disposable isolated environments first. Compare native platform facilities and lightweight VMs for compatibility, cold start, file watching, executable bits, symlinks, Git metadata, cancellation, build speed and cleanup. A writable checkout in a separate worktree still shares Git metadata. Do not expose the real home, credential stores, control endpoint, host sockets or broad environment by default in contained mode. Keep credentials with Core; use a controlled broker only for authorized actions. User terminal interaction remains a separate human authority boundary. Explicitly report excluded capabilities.

**MCP and hooks:** [MCP](../../docs/mcp.md#trust-and-tool-permissions) currently distinguishes server startup from calls and honors `readOnlyHint` in ask sessions. The [MCP tools spec](https://modelcontextprotocol.io/specification/2025-11-25/server/tools) warns that annotations are untrusted absent a trusted server. Test a stricter mode in which an annotation alone never grants permission. Bind trust to server identity, executable/config digest and schema revision, invalidate on drift. Map project hook startup, skill resource access and extension loading too. Do not automatically start untrusted project services while listing a project in restricted mode. No blanket change to current policy without approval.

**Remote and pairing:** separately propose explicit local-only first startup plus opt-in authenticated sharing. Inventory existing Tailscale, PWA, iOS, desktop and [58](58-ssh-remote-projects.md) flows first. Distinguish service bind from device authentication. Preview who can connect, issue revocable device-scoped credentials over a protected channel, test rotation, expiry, logout and offline revoke propagation. Never place secrets in diagnostics or share links that outlive their purpose. Preserve stricter terminal requirements. Existing installs need a reviewed migration and recovery path, not an unannounced network change. Test fixture launchers with `NEXUS_HOST=127.0.0.1`, verify actual bind and clean shutdown before broader use.

## 3. Never mistake a retry for recovery

```mermaid
flowchart LR
  A[Validated request] --> B[Committed intent]
  B --> C[Dispatch may have begun]
  C --> D[Observed result]
  C --> E[Unknown after disconnect]
  E --> F[Inspect postcondition]
  F --> D
  F --> G[User decision]
```

1. Audit existing lifecycle events and crash points before adding storage. For each effect identify durable call identity, request fingerprint, origin, approval reference, resource revision, dispatch boundary and terminal observation. Add only missing fields via backward-compatible optional records. Commit a conservative dispatch marker **before** crossing the external boundary; never hold a SQLite writer lock across I/O. Atomic update with canonical result where possible. UI publication follows commit, not vice versa.
2. Reconcile on restart without invoking a provider or repeating effects. A known unsent intent is distinct from potentially sent. For uncertain writes compare a permitted read of the resulting revision to expected state; for services use authorized status lookup or a supported idempotency key; for unknown shell/browser effects show uncertainty. Do not claim exactly-once execution for arbitrary systems. A matching file alone need not prove causation. New attempts require explicit user direction and current policy.
3. Keep provider retry separate. Honor existing no-fallback-after-output and child-specific rules; never stitch together streams or treat a timeout as evidence of no effect. Persist a single user input identity through optimistic send and reconnect. On restart, expire unresolved approvals per current recovery policy and require a new one where applicable. Preserve clipped/expired evidence notices.
4. Optional future reversible file operation: bounded, local, opt-in preimage plus postimage digest for native edits only. Preview inverse diff; refuse if current state differs, wrong scope, secret/binary policy, unknown history or expired preimage. New explicit user action through the control plane, not automatic rollback. Never erase unrelated user work or promise undo of commands, remote actions or external workers. Decide retention and deletion policy before collecting any preimages.

## 4. Proof and rollout

- Add cases to `test_permissions.py`, `test_mutations.py`, `test_kernels.py`, `test_project_mcp.py`, `test_manager_authority.py`, `test_recovery.py` and linking/input suites. Inject cancellation or crash before and after intent, dispatch marker, external completion, result persistence and notification. Inject stale approvals and changed directories. Assert externally observed count, canonical terminal result count, no repeated execution, no new provider requests at boot, no lost user edits, no approval reuse.
- With synthetic secrets test error paths, logs, exports, notification previews, MCP responses, browser artifacts and inspector projections. Retain minimal metadata by default; keep diagnostic export explicitly selected and redacted. No silent rewriting of model context. Redaction at intake must be visible; do not mistake a sanitized UI for sanitized provider input.
- Separate observation, opt-in policy and default migration releases. Report extra prompts per solve, cold startup and tool overhead, abandoned requests, unknown effects, false denials and policy failures. Zero unauthorized effects or false certainty required. If containment fails, disable that option, preserve history and offer a user-selected alternative. Never relax limits as rollback. Document actual boundaries in [tools](../../docs/tools.md), [hooks](../../docs/hooks.md), [auth](../../docs/auth.md), daemon and worker docs.

Design references: [Claude Code isolation](https://www.anthropic.com/engineering/claude-code-sandboxing) separates filesystem and network controls; [LangGraph persistence](https://docs.langchain.com/oss/python/langgraph/persistence) illustrates checkpoint scope. Neither replaces Core's event history or proves that an external operation is safe to repeat.
