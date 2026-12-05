# 65 — Auto model pick for subagent pools

**Status: planning** (idea and answers from the user, 2026-12-05). Nothing is implemented.

## Goal

When an agent has several models in `[agents.models]` (for example `build = ["copilot/sonnet-5.5",
"claude/sonnet-5.5", "codex/terra-6.1"]`), a new subagent's model is picked from **provider usage and resets plus the
user's preference**, not uniformly at random. Providers with lots of quota left (or a window about to reset) are
favoured; a provider about to run out is avoided; a child already running on a provider that runs low is asked to
finish up so the orchestrator can continue on another provider.

## Decisions (user, 2026-12-05)

| # | Decision |
|---|---|
| D1 | Two pick modes per agent: `auto` (this plan) and `random` (today's uniform pick). **Default `auto`.** |
| D2 | In `auto` the user may mark one pool ref as **preferred**. While its provider is above the low cutoff (10%) it gets a strong boost (about ×3 weight), so it wins most picks but **not always**; below the cutoff it gets no boost. |
| D3 | Both kinds of "reset" count: (a) a window that resets soon (unused quota would be lost) is favoured; (b) Codex/Claude **reset credits** matter, and are best used mid-week — when the weekly budget is spent early (say after 3 days) and plenty of the week remains, not when the window resets soon anyway. |
| D4 | If every pool ref is low: pick the preferred ref if there is one, else uniform random. Copilot has only a monthly window; it is judged on that. |
| D5 | **No provider switch inside a running child** (prompt cache, signed thinking, one-timeline). A child whose provider runs low is told to wrap up; the orchestrator launches a replacement, which `auto` places elsewhere. |
| D6 | When a child is told to wrap up, the **parent is told too**, so the orchestrator does not end its work treating the early stop as completion. Needs careful design (see Step 4). |
| D7 | Providers with no usage data (API keys, pay-per-use) score **neutral**. |
| D8 | Subagents only. Root sessions keep today's model selection. |
| D9 | (Default, not objected to) The pick's reason is recorded in `model_pick` and shown on the child card in **both TUI and Rune**; Settings › Agents shows each ref's current auto odds. |

## Current state (evidence)

- `nexus-core/nexus/runtime.py` (~1484): a new child with a pool does `secrets.choice(eligible)` over refs whose provider
  is connected; records `snapshot["model_pick"] = {pool, eligible, chosen, skipped, note}`. `[agents.fallbacks]` are
  frozen next to it as `model_fallbacks`.
- `nexus-core/nexus/provider_usage.py`: per-provider windows `{label, used_percent, resets_at, period_seconds, kind}`
  with `kind` in `five_hour | weekly | monthly | other` (`other` = per-model side quotas, never gating). Codex and
  Claude also return `reset_credits: {available, expires_at[]}`. Usage is only fetched on demand by `GET /api/usage`
  (`server.py`); there is no background refresh or cache the runtime can read.
- Nexus reads reset credits but **cannot redeem them** (no endpoint wired).
- Settings › Agents already shows each pool ref's odds and per-model effort (`docs/config.md`).

## Design

### Score (per eligible ref, at child creation)

For each gating window `w` of the ref's provider (`five_hour`, `weekly`, `monthly`):

- `remaining = 100 − used_percent`; `time_left = (resets_at − now) / period_seconds` (clamped to [0.02, 1]).
- **Low** if `remaining < 10%` in any gating window (the "5h below 10%" rule; weekly the same; Copilot monthly).
- **Pace** `p_w = (remaining/100) / time_left`, clamped to [0.25, 4]. `p > 1`: under pace, quota will be wasted at the
  reset → favour. `p < 1`: burning faster than the window allows → disfavour.
- Ref weight `= min_w p_w` (the tightest window decides). No usage data → `1` (D7).
- Preferred ref (D2), not low: weight × 3.
- Low refs are excluded unless every ref is low (D4).
- Pick: weighted random over the remaining refs. Randomness spreads concurrent children (D2/Q6 answer); optionally
  damp a provider by the number of its children already running (open question O3).

### Reset credits (D3b)

A credit is valuable when the weekly window is low/spent **and** a large share of the week remains (proposal: ≥ 40%,
roughly ≥ 3 days), or when a credit expires before the weekly reset. Because Nexus cannot redeem a credit, auto does not
count an unredeemed credit as headroom. Instead, when that condition holds, Nexus sends the user a notification
("Codex weekly budget is spent with 4 days left; you have 1 reset credit — a good time to use it"). Whether Nexus
should ever redeem by itself is open (O1).

### Usage cache

A Core-side usage cache (per provider, refreshed at most every ~2–5 min, and on demand when a child is created if
older than that) feeds both the pick and the low-usage watcher. `/api/usage` reads through the same cache. Fetch
failures leave the provider neutral, never excluded.

## Steps

1. **Usage cache + scorer** (`provider_usage.py`, new `model_pick` helper): pure scoring function with unit tests
   covering pace, low cutoff, Copilot monthly-only, no-data neutral, preferred boost, all-low fallback.
2. **Config + pick**: `[agents.pick]` (`agent = "auto" | "random"`, default `auto`) and `[agents.preferred]`
   (`agent = "provider/model"`, must be in that agent's pool). `runtime.py` uses the scorer; `model_pick` gains
   `mode`, `preferred`, per-ref `weight` and a short `reason` (e.g. `codex: 72% 5h left, resets in 40m`). Docs:
   `docs/config.md`, `docs/agents.md`, `GET /api/agent` `subagent` block.
3. **UI (TUI + Rune, parity skill)**: Settings › Agents gets the mode toggle and a preferred marker; odds show live auto
   weights; the child card shows the pick reason. Manifest entries checked by `interface/check_manifest.py`.
4. **Wrap-up on low usage (D5, D6)** — needs its own design pass before code:
   - The watcher notices a provider crossing the low cutoff while children run on it, and once per child injects a
     visible notice into the child's context (in the timeline, as everything the model receives): wrap up, report
     what is done and what is left.
   - The parent gets a matching note so it knows the stop is early, not completion. The child's report is marked
     `stopped: provider low` in the child result the parent receives.
   - Risks to settle: the parent ending its turn between the notice and the child's report (a background child's
     report already wakes the parent; a `wait=true` parent must get the marked result); several children on one
     provider notifying at once (one combined parent note); the replacement child being placed on the same provider
     (excluded by the low rule until the window resets); the parent itself running on that provider (out of scope,
     D8). Nexus does not launch the replacement itself; the orchestrator does.
5. **Reset-credit advice** notification (D3b) once the cache exists.

## Open questions

- O1: Should Nexus ever redeem a reset credit itself (needs a known endpoint and, per use, the user's approval), or
  only advise?
- O2: Exact numbers: preferred boost ×3, low cutoff 10% (all window kinds?), credit "good time" ≥ 40% of the week left.
- O3: Damp a provider's weight by its running children, or rely on randomness alone?
- O4: How `[agents.fallbacks]` interacts with auto (fallbacks stay ordered and frozen; should a low fallback be skipped?).
