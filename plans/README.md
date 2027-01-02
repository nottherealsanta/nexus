# Nexus plans

One file per piece of work. Current behavior is in [docs/README.md](../docs/README.md); deliberate changes from old
Nexus are in the [porting ledger](../docs/porting-ledger.md). Older plan history is in git.

## Rules every item keeps

- Keep the visible, ordered context timeline (rules and the external worker exception are in
  `AGENTS.md`); deletion and clipping are announced.
- Rune is the preferred client and the TUI keeps its current capabilities (user, 2026-12-22). New capabilities are Rune
  only, with a ledger row; a change to something the TUI already does lands in both in the same change
  ([client rule](complete/25-release/README.md#client-rule-user-2026-12-22),
  [parity skill](../.agents/skills/nexus-ui-parity/SKILL.md)). NSH is frozen.
- Mobile is a cut-down client ([05](complete/05-mobile-and-design.md)); desktop surfaces never ship there.
- Real-provider calls and anything that spends money need the user's approval first.
- CI is deferred (user, 2026-11-04). Do not work on it unless asked.

When an item lands: tick it in its file and update the docs it touches. Keep "not verified" honest. Decisions go in
[decisions.md](decisions.md).

## Open work, in suggested order

**Everything still open from plans 05–90 is in one file: [remaining.md](remaining.md)** (2027-01-02). Those plan files
are in [complete/](complete/). Newer plans are listed here.

| # | File | State | Next step |
| --- | --- | --- | --- |
| 102 | [Tickets: a board for work that outlives a session](102-tickets.md) | On `main` (2027-01-01), not released | A week of real use, then keep or stop (≥ 2027-01-08) before automatic starts or voice |
| 98 | [Nexus on WhatsApp](98-whatsapp.md) | Direct chat and groups on `main` (2027-01-02), not released; the bridge still talks to a separate test Nexus | Use it for some days; join the real Nexus only after plan 101 is approved |
| 99 | [Harness reliability: what past sessions lose time to](99-harness-reliability.md) | On `main` (2027-01-01), not released | Use it for a week, then run its "Measure afterwards" queries (≥ 2027-01-08) |
| 100 | [A phone for Nexus](100-phone.md) | Research done, design proposed; nothing approved to build | The user names the tasks and apps, and decides on the kind of phone |
| 101 | [Nexus as one assistant for everything](101-connections.md) | Being designed: many doors (WhatsApp, voice, desktop), named agents, many areas; order of work updated 2027-01-01 | The umbrella reminder (104), then calendar and order emails, read-only |
| 103 | [Named agents in General](103-named-agents.md) | Nex, Annie and Knuth on `main` (2027-01-02), not released | The user uses them for some days; then hearing back (step 4); voice waits for the user |
| 104 | [Routines: an agent tells you what you asked it to watch for](104-routines.md) | Steps 1–3a on `main` (2027-01-02), not released | The umbrella for a week; name the agent in Rune's Automations list; one-off reminders |
| 97 | [Desktop light mode review](97-light-mode/index.html) | Standalone mockup only; open the HTML locally | Review the macOS and web layouts before implementation |
| 96 | [Turn changes: a diff of what this agent changed in this turn](96-turn-changes.md) | Planning, deferred by the user (2026-12-28) | On the user's go-ahead: step 1, measure how often commands of different sessions overlap |
| 95 | [Phone: the Ledger look, reliability and smoothness](95-phone-ledger-redesign.md) | Landed, not released | The user tries it on the iPhone |
| 93 | [Settings design refresh](93-settings-design.md) | First Appearance slice in progress | Validate both clients and review paired screenshots |
| 92 | [Codex: stop paying for the system prompt on every request](92-codex-instructions-cache.md) | Steps 1–3 and 5 landed; live smoke test and step 7 measurement open | Restart Core, run the smoke test, then measure Codex cache gaps (≥ 3 days) |
| 97 | [Manager full tools](97-manager-full-tools.md) | On `main`: ordinary tools, risk gate, spoken confirmation and no permission prompts for the Manager | Verify live |

## Complete

In `plans/complete/`. Moving a plan does not certify unchecked work complete. Open items of plans 05–90 are in
[remaining.md](remaining.md), which also lists the dropped ones (75–80, 84, 86 and the phone overhaul, 57).

| # | File | Follow-ups still open |
| --- | --- | --- |
| 94 | [Response speed metrics](complete/94-response-speed-metrics.md) | Paired screenshots |
| 91 | [Cascade Manager voice: Core STT/TTS with MiniCPM5 on hamming](complete/91-cascade-manager-voice.md) | Slow turns to first audio not re-measured end to end with MiniCPM5; planned latency mitigations |

**Still being discussed:** [planning/](planning/README.md) holds ideas that are not yet plans: the
`nexus.santa.build` install script and docs site, [multiplayer](planning/multiplayer.md) and the
[NSH restart input-response fix](planning/nsh-restart-inputs.md).
