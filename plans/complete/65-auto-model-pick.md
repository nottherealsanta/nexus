# 65 — Auto model pick for subagent pools

**Status: planning** (idea and decisions from the user, 2026-12-05). Nothing is implemented. This file is the
detailed plan; each step lists its files, acceptance and checks.

## 1. Goal

When an agent has several refs in `[agents.models]` (for example
`build = ["copilot/sonnet-5.5", "claude/sonnet-5.5", "codex/terra-6.1"]`), a new **subagent's** model is picked from
**provider usage, reset timing and the user's preference** instead of uniformly at random:

- a provider with plenty of quota left, or whose window resets soon (unused quota would be lost), is favoured;
- a provider about to run out (below 10% in any limiting window) is avoided;
- the user can mark one ref as preferred; it is picked most of the time while its provider has quota;
- a child already running on a provider that runs low is told to wrap up, and its parent is told, so the orchestrator
  continues the work in a new child that auto places on another provider;
- reset credits are suggested when using one is worth it, and redeemed only with the user's approval.

## 2. Decisions (user, 2026-12-05)

| # | Decision |
|---|---|
| D1 | Two pick modes per agent: `auto` (this plan) and `random` (today's uniform pick). **Default `auto`.** |
| D2 | In `auto` the user may mark one pool ref as **preferred**: ×3 weight while its provider is above the 10% cutoff, so it wins most picks but not always. No boost below the cutoff. |
| D3 | "Reset" means both (a) a window that resets soon (spend it or lose it) and (b) Codex/Claude **reset credits**, which are best used mid-window: the weekly budget is spent early (say after 3 days) and much of the week remains. |
| D4 | If every pool ref is low: the preferred ref if set, else uniform random. Copilot has only a monthly window and is judged on it. |
| D5 | **No provider switch inside a running child.** A child whose provider runs low is told to wrap up; the orchestrator launches a replacement. (The existing turn-only fallback on a hard provider error stays; see §6.) |
| D6 | The wrap-up notice goes to the child, and the **parent is told too**, so it does not end its work treating the early stop as completion. |
| D7 | Providers with no usage data score **neutral**. |
| D8 | Subagents only. Root sessions keep today's selection. |
| D9 | The pick's reason is recorded in `model_pick` and shown on the child card in **both TUI and Rune**; Settings › Agents shows each ref's live auto odds. |
| D10 | Redeeming a reset credit **always needs the user's approval** (O1, answered). |
| D11 | Proposed numbers accepted, to be checked against references (done in §3): 10% low cutoff, ×3 preferred boost, a credit is worth using with ≥ 40% of its window left. |
| D12 | A provider's weight is damped by the children already running on it (O3, answered). |
| D13 | `auto` also covers fallbacks (O4, answered): see §6. |

## 3. Reference findings (checked 2026-12-05)

**Codex resets** — [OpenAI: How resets work in Codex](https://help.openai.com/en/articles/20001498-how-resets-work-in-codex):

- Kinds: free *banked* resets (saved, expire), *automatic/global* resets (applied by OpenAI, not banked), *purchased*
  instant resets. Nexus only sees banked ones (`GET …/wham/rate-limit-reset-credits`).
- A full banked reset restores the main allowances to 100%: **Plus/Business: 5-hour and weekly; Pro: weekly only;
  Go: monthly**. An allowance already at 100% is not restarted; the reset is consumed only if it restores something.
- **Using a reset restarts the period**: "if a weekly period that was due to end on Friday restarts on Tuesday, its
  next refresh is the following Tuesday". So a credit's value is the time left in the window when used: redeeming with
  4 days left gains ~4 days of quota; redeeming with 2 hours left gains almost nothing. This supports D3's "use it
  mid-week when the budget is spent".
- Usage settings refuse a reset while every covered allowance has ≥ 80% left. The desktop app's **"Allow your
  assistant to use resets" requires the main 5-hour or weekly allowance to have 10% or less remaining** — OpenAI's
  own threshold, which supports the 10% cutoff.
- Redemption UI: desktop/web Usage settings, CLI `/usage` → *Redeem reset*. Third-party tools (Hermes
  [reset-rescue](https://hermes-agent.nousresearch.com/marketplace/reset-rescue), pi-reset-usage-limit) redeem through
  the **undocumented** `POST /backend-api/wham/rate-limit-reset-credits/consume`; Hermes redeems expiring credits 10 and
  4 minutes before expiry and confirms by reading usage back. OpenAI: usage "may take a short time to update. Don't
  redeem … another reset just to test whether the first worked."
- The usage endpoints can return 429 ([openai/codex#37934](https://github.com/openai/codex/issues/37934)): poll
  gently, back off, never loop.

**Claude resets** — [Claude: What is a limit reset?](https://support.claude.com/en/articles/17007452-what-is-a-limit-reset):

- Typed: **five-hour** (refills the 5-hour limit), **weekly** (refills the weekly limit), and model-specific resets
  such as **Fable** (gives back the week's Fable usage and refills the 5-hour limit). Weekly limits still reset on the
  usual day; resets can be used before reaching a limit, cannot be undone, and expire.
- Redemption only in claude.ai / Desktop / Mobile (Settings › Usage › "Reset for free"); "not currently available in
  Claude Code". **No known API**: Nexus can only advise and link.
- Nexus's `parse_claude_reset_credits` currently sums `resets_left` across grants and drops the type.

**Copilot** — since **1 June 2026** Copilot uses usage-based billing: a monthly allotment of GitHub AI Credits replaces
premium requests ([GitHub blog](https://blog.github.com/news-insights/company-news/github-copilot-is-moving-to-usage-based-billing/),
[docs](https://docs.github.com/en/copilot/reference/copilot-billing/request-based-billing-legacy/what-changed-with-billing)).
Cost depends on model and tokens; counters reset monthly. Paid plans may allow paid overage: auto must treat "over
the allotment" as low and never steer work into paid overage. Nexus already reads `quota_snapshots` and
`token_based_billing`.

**Prior art**: CodexBar shows a pace indicator ("ahead of a steady pace through the window"), the same idea as the
pace score below. No surveyed tool routes subagents by quota; LiteLLM/claude-code-router route on configured rules or
errors, not remaining plan quota.

## 4. Current state in Nexus (code map, 2026-12-05)

| Area | Where | Today |
|---|---|---|
| Pool pick | `nexus-core/nexus/runtime.py:1482–1506` | `secrets.choice` over refs with a connected provider; `snapshot["model_pick"] = {pool, eligible, chosen, skipped, note}`; fallbacks frozen as `model_fallbacks`, efforts as `model_efforts`. |
| Fallback | `nexus-core/nexus/loop.py:377–391`, `runtime.py:4071–4085` | On `ProviderError`/`AuthError`/`CredentialError` before any stream event (never on network errors) the turn switches to the next fallback with a visible `[Nexus notice: model fallback]`. **Turn only**: the session row keeps its model (`runtime.py:4081`). `docs/config.md:43–46` wrongly says the fallback "remains the child's model". |
| Config | `nexus-core/nexus/config.py:25–28, 63–65, 112–147, 403–455` | `agents.models`, `agents.fallbacks`, `agents.efforts`; schema text says "picks one with equal probability". `usage.refresh_minutes` default 10, range 1–1440 (`:35, 61–62`). |
| Usage | `nexus-core/nexus/provider_usage.py:720–782`, `server.py:486–490, 889–893, 2842–2864` | `UsageCache` persists snapshots in SQLite, coalesces refreshes, and `run()` is a lifespan task. Created in `build_app`; **the runtime cannot reach it** yet. 15 s fetch timeout; errors are per provider. |
| Child reports | `runtime.py:3401–3440, 3569–3622` | `wait:false` → report delivered later via `_notify(parent, …)`; `wait:true` → returned as the tool result; reports end with the size footer. |
| Notices | `runtime.py:1804–1826` (`_notify`) | Busy session: delivered before its next model call; idle: starts a turn; archived: kept as context. |
| Approvals | `runtime.py:1891–1902, 4504+` | Tool-call approvals inside a session. No Core-level "approve an action" outside a session; the `notify` tool is automation-only (`automations/service.py:545–573`). |
| API | `server.py:928–935`, `docs/agents.md:327–330` | `GET /api/agent` → `subagent: {pool, fallbacks, effective}`. Session JSON `snapshot` summary includes `model_pick` (`snapshot.py:213–215`). |
| TUI | `nexus-tui/src/app.rs:16465–16504, 16673–16705, 16946–16973`; child cards `timeline.rs:4180, 4535`, `app.rs:14129–14138` | Settings › Agents edits pools/fallbacks/efforts, shows "one picked at random" with equal `100/eligible` odds. Cards show the child's model, not `model_pick`. |
| Rune | `nexus-rune/src/settings.rs:49–56, 99–102, 235–241`; cards `rows.rs:361–380` | Agents page shows metadata only; **no pool/fallback/effort editing** (row allowlist omits them). Cards show `c.model`. |
| Manifest | `interface/manifest.toml:472–476`, `interface/check_manifest.py:254–282` | Settings › Agents section; checker validates row ids, kinds, scopes, clients. |
| Tests | `nexus-core/tests/test_children.py:234–352`, `test_provider_usage.py`, `test_subscription_usage.py`, `test_server.py:70+` | Pool pick, `/api/agent` subagent block, usage parsing/cache. |

## 5. Scoring (auto mode)

Inputs per eligible ref (provider connected, as today): the provider's cached usage snapshot, the count of running
children on that provider, and whether the ref is preferred.

1. **Data check.** No snapshot, a fetch error, no gating windows, or a snapshot older than 30 min → *neutral*:
   weight 1, never low (D7). Reason: `no usage data`.
2. **Gating windows**: kinds `five_hour`, `weekly`, `monthly` (Copilot's monthly AI-credit allotment). `other`
   (per-model side quotas) never gates, as today.
3. For each gating window: `rem = clamp(1 − used_percent/100, 0, 1)`;
   `tl = clamp((resets_at − now) / period_seconds, 0.02, 1)` (`tl = 1` when `resets_at` is unknown);
   `pace = clamp(rem / tl, 0.25, 4)`.
   `pace > 1`: under pace, quota will be lost at the reset → favour. `pace < 1`: burning faster than the window allows.
4. **Low** if any gating window has `rem < 0.10`, or Copilot is over its allotment (overage).
   **Hysteresis**: once low, a provider stays low until that window resets or `rem ≥ 0.15`, so picks and wrap-up
   notices do not flap around the cutoff.
5. `weight = min(pace over gating windows)` (the tightest window decides).
6. **Running children (D12)**: `weight /= 1 + 0.5 × running`, where `running` counts busy, non-archived children on
   that provider across Core. This spreads a burst of launches without making them deterministic.
7. **Preferred (D2)**: if not low, `weight × 3`.
8. **Choose**: weighted random over non-low refs. If all are low (D4): the preferred ref if eligible, else uniform
   over eligible refs; `model_pick.note` says so. If none is eligible: today's behaviour (agent file's model, else the
   parent's).

Example (the user's `build` pool, copilot preferred, no children running):

| Ref | Windows | Pace | Weight | Odds |
|---|---|---|---|---|
| codex/terra-6.1 | 5h 80% left, 2h of 5h left → 2.0; weekly 60%, 3 of 7 days left → 1.4 | 1.4 | 1.4 | 28% |
| claude/sonnet-5.5 | 5h 30%, 4h left → 0.375; weekly 50%, 5 days left → 0.7 | 0.375 | 0.375 | 8% |
| copilot/sonnet-5.5 | monthly 70%, 20 of 30 days left → 1.05 | 1.05 | 3.15 (×3) | 64% |

If codex's 5h drops to 8% it is excluded until its 5-hour window resets: copilot ~89%, claude ~11%.

**Recorded on the child** (`snapshot.model_pick`, frozen; existing keys kept):
`mode` (`auto`/`random`), `preferred`, `usage_at` (snapshot time), and per ref `{ref, weight, odds, low, reason}`,
plus `chosen` and a one-line `reason` for the chosen ref, e.g. `codex: 5h 80% left (resets 2h), weekly 60% (3d) ·
28% odds`. Constants (10%, 15%, 30 min, ×3, 0.5, clamps) live in one module, not in config.

## 6. Fallbacks under auto (D13)

Fallbacks keep today's semantics: only on a hard provider/auth/credential error before any stream event, never on
network errors, **for that turn only**, with the visible fallback notice. Changes:

- With `[agents.fallbacks]` configured, the list keeps its order but a ref whose provider is **low at failure time**
  is skipped (recorded in the notice).
- With no fallbacks configured and mode `auto`, the fallback candidates are the **other pool refs**, ordered by their
  auto weight at failure time, low ones skipped.
- A quota/usage-limit error (429 with a usage-limit body) marks that provider low in the cache at once, so the next
  picks avoid it without waiting for a refresh, and triggers the wrap-up check (§7) for that provider's other children.
- Fix the `docs/config.md:43–46` wording to match the code (turn-only).

## 7. Wrap-up when a provider runs low (D5, D6)

**Trigger.** A usage watcher in Core (subscribed to `UsageCache` refreshes and to quota errors) finds providers that
became low (§5 rule 4). For each running child on such a provider — created by auto *or* random, since the risk is the
same — that has not been told for this window:

1. **Child notice** via `_notify(child, …)`, visible in its timeline like every notice:
   `[Nexus notice: provider usage low] codex 5-hour usage is at 7% (resets 14:20). Finish the current step, then end
   your turn with a report: what is done, what is left, and anything the next agent needs. Do not start new work.`
   Once per child per window (key: provider + window kind + `resets_at`).
2. **Step cap.** After the notice the child gets at most 5 more steps (or its remaining budget if smaller); the existing
   last-step rule then asks for a text-only answer. This bounds spend if the model ignores the notice.
3. **Early-stop marker.** The child's final report (background delivery or `wait:true` tool result) starts with
   `Stopped early: codex usage low (5h 7%, resets 14:20). Work may be incomplete; continue it in a new child.` If the
   child instead fails with a quota error, the failure report carries the same marker.
4. **Parent note, without ending the parent too early.**
   - Parent **busy** (including blocked in `wait:true`): a short steer via `_notify(parent, …)` before its next model
     call: `[Nexus notice] child "Implement X" (build, codex/terra-6.1) was asked to wrap up: codex usage low. Expect an
     early report; continue the remaining work in a new child.` If several children of one parent are told in the
     same refresh, one combined note.
   - Parent **idle**: no separate wake-up (that would spend a parent turn on nothing). The marked report wakes it
     through the existing report path; the marker carries the same message.
   - The orchestrate prompt gains one line: a report marked *Stopped early* is not completion; continue the remaining
     work in a new child (auto avoids the low provider). Built-in prompt text is frozen per session, so this reaches
     new sessions only, as the prefix rule requires.
5. **No automatic relaunch.** Nexus never starts the replacement; the orchestrator does (no new delegation path).
6. **Edge cases.**
   - Child idle but alive (finished its turn, waiting): no notice; its next new turn would be on a low provider, so
     `message_session` to it adds a one-line warning to the tool result for the parent.
   - External worker children (Claude Code / agy ACP): notice delivered only where their transport accepts steering;
     otherwise only the parent note. To be confirmed in the step's design.
   - Root sessions (D8) get no notices. A root orchestrator on a low provider is out of scope.
   - Provider recovers (reset or redeemed credit) before the child stops: no "never mind" notice; the child finishes
     its wrap-up as asked.

## 8. Reset credits (D3b, D10)

**When a credit is worth using** (evaluated on each usage refresh):

- *Spent early*: a covered allowance has `rem ≤ 0.10` and `tl ≥ 0.40` (weekly: about 2.8 days or more left), and for a
  5-hour-only credit the weekly allowance is not itself low (refilling 5 h is useless when weekly gates).
- *Expiring*: a credit expires before the next scheduled reset of what it covers and some covered allowance is below
  80% (below that Codex does not consume it); suggested 24 h and again 1 h before expiry.
- Coverage: Codex by plan (Plus/Business 5 h + weekly, Pro weekly, Go monthly; unknown plan → weekly); Claude by
  grant type (step 1 adds the type to the parse; Fable-type credits only count when a Fable model is in some pool).

**What happens**:

- **Codex**: a Core action request **Redeem a Codex reset?** with the reason (e.g. `weekly 4% left, resets in 4d 3h;
  1 credit, expires 12 Dec`). On approval Core calls `POST …/wham/rate-limit-reset-credits/consume` once, then
  re-reads usage after a short delay and reports the result; it never retries blindly or redeems a second credit to
  test. The endpoint is undocumented: it sits behind a `usage.redeem_resets` switch (default on, but every use still
  needs approval) and is disabled automatically if the call shape fails.
- **Claude**: no API, so the request has only **Open Claude usage** (link to `claude.ai/settings/usage`) and
  Dismiss.
- Auto never counts an unredeemed credit as headroom.
- **Surface**: this is a user decision about the account, not part of any agent's context, so it must not be a
  tool-call approval inside a session (one-timeline rule). It goes to the user's notification dropdown with
  Approve/Dismiss and to the provider usage popup as a **Redeem reset** button next to the credit count. The
  notification dropdown today belongs to the Manager (`docs/manager.md`); step 6 confirms it can carry a Core
  action request, or adds a small Core notification type for it.

## 9. Configuration and API

```toml
[agents.pick]          # per child-capable agent; missing = "auto"
build = "auto"         # or "random"

[agents.preferred]     # optional, must be a ref in that agent's [agents.models] pool
build = "codex/terra-6.1"

[usage]
refresh_minutes = 10   # existing
redeem_resets = true   # new: allow the approval-gated Codex redeem call
```

- Validation in `config.py`: mode values, preferred ref present in the pool (a stale preferred ref after a pool edit is
  reported in `errors` and ignored, not fatal); schema text for `agents.models` no longer says "equal probability".
- `GET /api/agent` `subagent` block gains `pick: {mode, preferred, usage_at, odds: [{ref, weight, odds, low, reason}]}`
  computed from the current cache (no fetch), so Settings can show live odds.
- Session JSON: extended `model_pick` (§5) in the existing snapshot summary.
- Usage: the runtime gets a reference to `UsageCache` (wired in `build_app`); at child creation, if the snapshot is
  older than 5 min, one coalesced refresh is awaited for at most ~3 s, else the stale snapshot is used. A 429 backs off
  that provider's refresh (respecting `Retry-After`).
- `POST /api/usage/reset-credits/{provider}/redeem` (approval-backed, Codex only) and the action request records.

## 10. Steps

Dependencies: 1 → 2 → (3, 4, 5 in any order); 6 after 1; 3 needs the Rune pool editor (3a).

1. **Usage access + scorer (Core, no behaviour change).**
   New `nexus-core/nexus/model_pick.py`: pure `score(pool, usage, running, preferred, now)` and `choose(...)`; wire
   `UsageCache` into the runtime; add the Claude grant type to `parse_claude_reset_credits`; hysteresis state.
   Accept: unit tests for pace, cutoff, hysteresis, Copilot monthly and overage, neutral on missing/stale/error,
   running-children damping, preferred boost, all-low fallback, deterministic odds with a seeded RNG.
   Check: `uv run pytest tests/test_model_pick.py tests/test_provider_usage.py`.
2. **Config + auto pick + fallbacks (Core).**
   `config.py` (`agents.pick`, `agents.preferred`, `usage.redeem_resets`), `runtime.py` pick (auto default, random
   kept), extended `model_pick`, fallback ordering/skipping (§6), quota error → provider low, `/api/agent` `pick`
   block. Docs: `docs/config.md` (incl. the fallback wording fix), `docs/agents.md`, `docs/api.md`, `docs/daemon.md`.
   Accept: `test_children.py` covers auto/random/preferred/all-low/stale-usage picks and the snapshot fields;
   fallback tests cover skip-low and pool-as-fallback; existing tests pass.
   Check: focused pytest, then `nexus check`.
3. **UI (TUI + Rune, `nexus-ui-parity` skill).**
   3a. Rune Settings › Agents gains pool, fallback and effort editing at TUI parity (a plan 64 gap; it blocks 3b).
   3b. Both clients: mode toggle (Auto / Random), preferred marker on one pool ref, odds from `pick.odds` with low refs
   marked and the reason on focus/hover; the child card's model line shows the pick reason (from the child's
   `snapshot.model_pick`). Manifest rows in `interface/manifest.toml`.
   Accept: shared mock scenarios + screenshots of both clients (TUI and Rune skills), `interface/check_manifest.py`.
4. **Wrap-up flow (Core + prompt).** §7: watcher, child notice, step cap, early-stop marker in both report paths,
   parent steer/combined note, idle-parent rule, orchestrate prompt line, `message_session` warning.
   Docs: `docs/daemon.md`, `docs/agents.md`, `docs/loop.md`.
   Accept: tests with a fake usage cache: busy child notified once per window; parent busy → one combined note;
   parent idle → no extra turn, marked report wakes it; `wait:true` result marked; step cap enforced; recovery does
   not re-notify; root sessions untouched. One real-daemon run with a forced-low provider, checked in the TUI.
5. **Clients for notices/markers.** Both clients render the new notice and the *Stopped early* marker clearly (likely
   existing notice styling). Parity screenshots.
6. **Reset-credit advice and approval-gated redeem.** §8: worth-using rule, notification/action request, usage-popup
   button in both clients, Codex consume call behind `usage.redeem_resets`, read-back confirmation, Claude link only.
   Accept: unit tests for the rule (spent-early, expiring, coverage by plan/type, 5-hour-only guard); the consume call
   is never made without an approval record; a mocked 403/429 surfaces once with no retry loop. A real redeem only
   with the user present and their explicit go-ahead.
7. **Close-out.** Update `plans/README.md` and this file; `nexus check`; commit and push.

## 11. Risks

- **Undocumented Codex consume endpoint** may change or be refused; it stays behind approval and a switch, and the
  link to Codex's own Usage page is always offered.
- **Usage freshness**: providers update usage with a lag and can 429; picks tolerate stale data (neutral after 30 min)
  and never block child creation for more than ~3 s.
- **Shared accounts**: other clients (Codex CLI, claude.ai) spend the same quota; only usage snapshots see that, the
  running-children damping does not.
- **Model compliance**: the wrap-up notice relies on the model; the step cap bounds the cost if it ignores it.
- **Prefix/caching**: notices are ordinary context messages (no tool or system-prompt changes); the orchestrate prompt
  line applies to new sessions only.

## 12. Open questions (small; defaults are used unless the user objects)

- Q1: Step cap after a wrap-up notice: 5 steps?
- Q2: Should the wrap-up rule also apply to children on a provider that is merely over pace (`pace < 0.5`) but not yet
  below 10%? Default: no, only the 10% cutoff.
- Q3: Does `random` mode also skip low providers? Default: no; `random` stays exactly today's behaviour.
