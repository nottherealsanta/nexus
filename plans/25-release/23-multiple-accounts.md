# 25/23 — Multiple accounts per provider

User request (2026-12-24): several accounts per provider in 0.25. A second Claude account appears as "Claude 2".

## Outcome

Signing in to another account of a provider adds it beside the first, with its own credentials, models, usage and
limits. The first account keeps its id, label, credentials and behavior. Existing sessions and settings need no migration.

## Design

An account is a provider **instance**: `claude-2/<model>` is a model ref like any other. The base provider (`claude`)
decides the wire dialect, endpoint, catalog and prices; the instance id decides credentials, sign-in state, usage and
origin. A separate account field was rejected: refs are plain strings in sessions, config, agents and automations.

| Topic | Decision |
| --- | --- |
| Registry | `<home>/accounts.json` (no secrets): `id`, `base`, `label`, `state` (`pending`, `active`, `removed`). Same ownership, lock and atomic-write rules as `auth.json` |
| Ids and labels | `<base>-N` from 2; default label is the short base name plus N ("Claude 2", "ChatGPT 2"). Labels can be renamed, ids cannot. The number of an account that was ever active is never reused, so an old session cannot move to another account |
| Which providers | Every one in `SIGN_INS`. Not `mock`, `claude-code` or `agy` |
| Credentials | Same file as the base provider, under the instance id. Extra accounts **never** read environment credentials and do not offer `cli-profile`: both belong to the first account |
| Same account twice | When the provider returns an identity (Claude account + organization; ChatGPT user + workspace), a sign-in matching another account fails and names it. Nothing is stored. Without an identity it is allowed |
| First sign-in | The account stays `pending` until it succeeds. A failure keeps it so the user can retry; cancel or a Core restart drops it. The CLI drops it on failure too |
| Disconnect and remove | Disconnect keeps the row. Remove deletes the credentials and leaves a `removed` record; refs still parse, and a turn fails with "Claude 2 was removed; choose another model". The first account cannot be removed |
| Reasoning | Signed or encrypted reasoning is tagged with the instance id and is not replayed to another account |
| Switching | Never automatic. Existing agent fallbacks may name `claude-2/<model>`, which is the way to opt in |

## API

- `GET /api/provider`: every row gains `base`, `account` (1 for the first) and `state` (`active`, or `pending` until the
  first sign-in succeeds); extra accounts follow their base.
- `POST /api/provider/{base}/account` → 201 with the pending row. Sign-in then uses `/api/provider/{id}/login`.
- `PATCH /api/provider/{id}/account` `{label}`; `DELETE /api/provider/{id}/account` → 204. Extra accounts only.
- Event `provider.account` `{provider, base, label, action}`: `added`, `renamed` or `removed`.
- Usage rows gain `base`; models from `GET /api/model` gain `provider_label` and `provider_base`.
- CLI: `nexus login <provider> --new`; `login`, `logout`, `status` and `models` accept instance ids.

## Clients

- **Rune (new capability):** "Add another account", Rename and Remove in provider details. Icons use `base`; the picker,
  composer, timeline and usage show the label.
- **TUI (existing displays only):** the same label wherever a provider is shown (picker, composer, header, Settings, usage). A turn's
  timeline footer names only the model, as today. No add, rename or remove; ledger row.
- **Phone:** lists and uses accounts; adding one there needs the user's approval ([scope](../05-mobile-and-design.md#mobile-scope)).

## Steps

- [x] 23.1 Core: registry, per-account sign-ins and stores, `hub`, `providers`, `catalog`, reasoning origin (2026-12-24, `1e278240`)
- [x] 23.2 Core: server routes and CLI (2026-12-24, `b76cd661`)
- [x] 23.3 Core: usage rows, Manager consent (per account, notice always names the provider) and doctor (2026-12-24,
  `5ae3d29b`, `de588075`)
- [ ] 23.4 Rune: account actions, icons and labels. Reviewed 2026-12-24 (Rune `592a4b1`, branch `25/23-accounts`), with
  the web client run against an isolated Core using made-up Groq keys; left: push to Rune's `main`, pin
- [ ] 23.5 TUI: labels. Reviewed 2026-12-24 (TUI `7991c45`, branch `25/23-accounts`); left: push to the TUI's `main`, pin
- [ ] 23.6 Docs (`auth.md`, `llm-providers.md`), ledger row, screenshots, pins, `nexus check`
  - Docs and ledger row landed 2026-12-24. Local branch `25/23-land` (`42b94911`) pins both clients. Its `nexus check`
    stopped at one Core test (3,842 passed); every later step passed when run separately. For step 09: that test,
    `test_message_session_interrupt_runs_before_pending_queue_and_steer`, already failed before this step (under CPU load
    7 of 40 at `166fd3fd`, 8 of 40 at `42b94911`). Likely cause, not proven: `_idle` in `test_children.py` returns in the
    gap between two queued turns. Left: land the pins after the clients are pushed, then one uninterrupted `nexus check`.
  - 2026-12-25: both clients are merged into their `25/final` and pinned on Prime `25/final`; not pushed. The flaky test is
    fixed (`_idle` waits for a quiet moment).
- [ ] 23.7 Live check with two real accounts (needs the user's sign-in and approval). The user agreed on 2026-12-25 to publish
  with this listed as not verified.

## Acceptance

- With no extra accounts, credentials on disk and existing API fields are unchanged.
- Two fake Claude accounts and two fake ChatGPT accounts each send their own token, refresh independently and show
  separate usage; environment credentials reach only the first.
- Duplicate, cancelled, failed, removed and restarted sign-ins behave as decided above.

Open finding: `docs/auth.md` says Claude's CLI profile uses no Keychain, but `claude_usage.oauth_credentials()` calls
`security`. Not changed here.
