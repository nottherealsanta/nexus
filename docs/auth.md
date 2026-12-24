# Auth

`nexus/llmhub/auth/` holds each provider's sign-in. It hands the provider
adapters a header source; adapters never see stored credentials
([llm-providers.md](llm-providers.md)).

| File | Role |
| --- | --- |
| `auth/__init__.py` | `SIGN_INS`: `codex`, `claude`, `copilot`, `grok`, `opencode`, `openai`, `groq`, `nvidia`, `opendesign` |
| `auth/store.py` | `CredentialStore`: `~/.nexus/auth.json` |
| `auth/device.py` | RFC 8628 device flow (copilot, grok) |
| `auth/api_key.py` | Pasted keys: `opencode`, `openai`, `groq`, `nvidia`, `opendesign` |
| `auth/codex.py` | ChatGPT OAuth: browser PKCE and device code |
| `auth/copilot.py` | GitHub.com device sign-in |
| `auth/grok.py` | SuperGrok device sign-in and Grok CLI proxy headers |
| `auth/opencode.py` | OpenCode Go API key (`api_key_auth`) |
| `auth/claude_direct.py` | Claude subscription OAuth and optional read-only CLI profile access |
| `auth/errors.py` | `AuthError`: short messages, never token material |

## Sign-in from clients

Both clients offer provider sign-in and sign-out on the Settings → Providers
page ([config.md](config.md#settings-layout)). `GET /api/provider` says how each
provider connects (`methods`) and, for API-key providers, where to get a key
(`key_hint`), its variable (`key_env`) and whether the key in use is stored or
from the environment (`key_source`, from `ApiKeyAuth.key_source()`). Every flow
uses `POST /api/provider/{id}/login` with the chosen `method`; the link and, for
device flows, the code arrive through `provider.login` events
(`verification_uri`, `user_code`) and `GET` on the same path reports progress.
A `browser` flow runs on the daemon's loopback listener and hands its URL to the
client to open, so it works when the client and daemon share a machine; a remote
client should use the device code. API-key providers get masked key entry.
`DELETE` cancels a pending flow and
signs out. Keys are never included in progress events. See
[Configuration](config.md).

## Several accounts of one provider

Core keeps extra accounts in `<home>/accounts.json`; it contains ids, base provider,
labels and state (`pending`, `active` or `removed`), never credentials. The first
account keeps the provider id (for example `claude`). Extra ids start at
`<provider>-2` (`claude-2`) and default to labels such as `Claude 2` or
`ChatGPT 2`. Labels can change; ids cannot, and a number that was active is never
reused. Credentials for extra accounts are stored in the provider's credential
store under that account id: `auth.json` for most providers, or
`claude-direct/auth.json` for Claude. Extra accounts never use environment
credentials or Claude CLI-profile credentials; those belong to the first account.

When ChatGPT or Claude returns an account identity, sign-in rejects an identity
already used by another account. Other providers do not currently report an
identity for this check; if a provider returns no identity, a duplicate sign-in
is allowed. An app-created account remains `pending` after a failed sign-in so
the user can retry. Canceling it or restarting Core drops it. `nexus login
<provider> --new` instead drops the pending account if sign-in fails.

Disconnect signs out but keeps an account row, so it can be signed in again.
Remove deletes its credentials and leaves a `removed` record; old model refs
still identify that account and will fail rather than switch accounts. The first
account cannot be removed. Browser sign-ins for accounts of the same provider
share that provider's loopback callback port (ChatGPT 1455, Claude 54545).

## The shared interface

Every sign-in class takes an optional `CredentialStore` and has:

| Member | Meaning |
| --- | --- |
| `methods` | Tuple of sign-in methods. First is the default |
| `async login(method, notify=print)` | Run the flow; `notify(str)` shows a URL or code to the user |
| `logged_in() -> bool` | Credentials exist. An API-key provider also counts its `$<ENV>` when nothing is stored. Claude asks the CLI |
| `logout()` | Delete the stored entry (under the lock) |
| `async headers() -> dict[str, str]` | Auth headers for one request; refreshes tokens when needed |

| Provider | `methods` | Flow |
| --- | --- | --- |
| `codex` | `("browser", "device")` | PKCE in a browser, or a device code. Clients offer both; the browser flow needs the daemon and browser on one machine |
| `claude` | `("browser", "browser-long", "cli-profile")` | Nexus-owned OAuth, or an explicitly selected read-only CLI profile |
| `copilot` | `("device",)` | GitHub device code (RFC 8628) |
| `grok` | `("device",)` | auth.x.ai device code (RFC 8628) |
| `opencode`, `openai`, `groq`, `nvidia`, `opendesign` | `("api_key",)` | Paste a key, or set `$OPENCODE_API_KEY`, `$OPENAI_API_KEY`, `$GROQ_API_KEY`, `$NVIDIA_API_KEY`, `$OPENDESIGN_API_KEY` |

CLI: `nexus login <provider> [--new] [--label LABEL] [--method M | --device]`,
`nexus logout <provider-or-account-id>`, `nexus status`, and `nexus models
<provider-or-account-id>`. `--label` requires `--new`. An unknown method for a
provider raises `AuthError`; `--device` maps to `device` for any provider.

## codex

Constants: issuer `https://auth.openai.com`, a public client id, redirect
`http://localhost:1455/auth/callback`, scopes `openid profile email offline_access`.

**Browser (PKCE).** A random verifier and its S256 challenge, a random `state`.
A one-shot HTTP server listens on `127.0.0.1:1455`. The authorize URL
(`/oauth/authorize`, with `id_token_add_organizations`, `codex_cli_simplified_flow`
and `originator=nexus`) is opened by the `browser_open` callable, or passed to
`notify` when that callable returns false. The daemon passes a callable that
publishes `Open <url> to sign in to ChatGPT.` instead of launching a browser, so
the client opens the link. The callback must be `GET /auth/callback`, with a code
and a `state` that matches (constant-time compare), otherwise `AuthError`. Waits
up to 300 s. The code is exchanged at `/oauth/token` with the verifier. A busy
port 1455 fails the flow; the device code is the fallback.

**Device.** `POST /api/accounts/deviceauth/usercode`, tell the user to open
`https://auth.openai.com/codex/device` and enter the code, poll
`/api/accounts/deviceauth/token` (HTTP 403 and 404 mean "not yet"; interval at
least 1 s, default 5 s, plus a 3 s safety margin; gives up after 900 s), then
exchange the returned authorization code and verifier at `/oauth/token`.

**Headers.** `authorization: Bearer <access>`, `originator: nexus`,
`user-agent: nexus/0.10`, plus `chatgpt-account-id` and
`x-openai-internal-codex-residency` when known. The access token is refreshed
when it is missing or expires within 60 s.

**Routing metadata.** The account id and the compute residency come from JWT
claims (`id_token`, then `access_token`; the account id may also come from
`organizations[0].id`). `no_constraint` residency is stored as none. JWTs are
decoded only to read these claims, never trusted for authorization, and tokens
over 16,384 characters are ignored.

## copilot

Device flow against `github.com/login/device/code` and
`/login/oauth/access_token` with a fixed OAuth app client id, scope `read:user`.
There is no Copilot token exchange: the GitHub token is the bearer. Before it is
saved, it is checked with `GET https://api.githubcopilot.com/models`. 403 means
no active Copilot plan or a blocked organization; other 4xx and 5xx are rejected.

Headers: `authorization: Bearer <github token>`, `user-agent: nexus/0.10`,
`openai-intent: conversation-edits`, `copilot-integration-id: copilot-developer-cli`.
GitHub Enterprise is not supported. This code never refreshes the token and has
no expiry handling.

## grok

Device flow against `https://auth.x.ai/oauth2` (`/device/code`, `/token`) with a
fixed client id, scope `openid profile email offline_access grok-cli:access api:access`
and `referrer=nexus`. Each poll waits 3 s longer than the server interval
(`extra_wait`) to stay clear of `slow_down`. The response must include a refresh
token, otherwise `AuthError`.

The access token is the bearer for the Grok CLI proxy and is refreshed when it
expires within 300 s.

**Client version requirement.** The proxy requires the Grok CLI's client
identity, including a current version. `headers()` raises `AuthError` unless a
version is found, in this order:

1. `$NEXUS_GROK_CLIENT_VERSION`
2. `~/.grok/version.json` (the installed Grok CLI): key `version`, then `stable_version`

A value must match `N.N.N` (1 to 4 digits each) with an optional
`-suffix`. The file is read up to 4096 bytes.

Headers: `authorization`, `x-xai-token-auth: xai-grok-cli`,
`x-grok-client-version`, `x-grok-client-identifier: grok-shell`,
`user-agent: xai-grok-cli`.

## opencode

An API key from the OpenCode Go subscription (opencode.ai/auth). `login` prompts
with `getpass` (no echo); the key must be non-empty, at most 4096 characters, and
contain no whitespace. `$OPENCODE_API_KEY` is used when set (a stored key wins if
both exist) and nothing is stored for it. Headers: `authorization: Bearer <key>`,
`user-agent: nexus/0.10`.

## claude (experimental Messages)

Methods: `browser` (default), `browser-long`, `cli-profile`. `nexus login claude` opens a PKCE browser sign-in against
`https://claude.ai/oauth/authorize`, using the public Claude OAuth client id and a loopback `/callback` on port 54545.
The callback requires a matching random state. Access/refresh tokens, expiry, authorization time, returned scope and
bounded account/org identity fields (when returned by the token endpoint) are stored in Nexus's
owner-only `claude-direct/auth.json` in the Nexus home; neither the shared provider `auth.json` nor Claude Code's
store is modified. Direct refresh uses its own process/file lock, independent of other providers. Refresh uses
`https://platform.claude.com/v1/oauth/token`, within five minutes of expiry, under the shared process/file lock.
Concurrent requests re-read the rotated credentials rather than refreshing the same token twice. Refresh failures
keep the last stored entry and never fall back to another account. Account/org metadata and authorization time remain
fixed on refresh; a returned account/org UUID conflicting with the stored identity rejects the refresh without
overwriting credentials. No CLI bootstrap identity request is made. Fresh browser authorization and owned-token refresh were
live-verified on 2026-11-28 in an isolated scratch home. It requests profile/inference/session/MCP/file scopes, not API-key creation.

Credential precedence: explicitly set `CLAUDE_CODE_OAUTH_TOKEN` (an invalid/empty value fails closed), then Nexus's
own browser login, then the selected Claude profile's `.credentials.json`. Only `sk-ant-oat` OAuth access tokens are
accepted. The same `CLAUDE_CONFIG_DIR` and `CLAUDE_SECURESTORAGE_CONFIG_DIR` precedence as the usage probe applies.
No Keychain access or fallback to another profile; CLI tokens are read-only and are never refreshed by Nexus.
An existing CLI login does not auto-connect direct mode or schedule its background usage. The `cli-profile` choice
records a token-free opt-in marker bound to the current profile environment; changing profiles requires selecting again.
An environment token can be used by explicit direct inference, but alone never marks direct mode connected.
`nexus login claude --method cli-profile` verifies an already-signed-in Claude Code profile without starting its
login or logout. A Keychain-only profile must use Nexus browser sign-in instead. The direct auth class is independent
of SDK auth; environment tokens are validated by the service, not refreshed locally.

`browser-long` uses the same PKCE callback, requests only `user:profile user:inference`, and asks the token endpoint for
31536000 seconds. The server may grant less; the stored expiry is authoritative. Any returned refresh token is discarded,
and the grant is never refreshed. Expiry requires fresh sign-in. This optional mode is offline-tested, not live-verified.

Headers: `authorization: Bearer <access>`, `anthropic-beta: oauth-2025-04-20`, `user-agent: nexus/0.10` (additional
feature betas are attached by the Messages adapter). Disconnect removes a Nexus-owned entry only; when using CLI
credentials it removes only the direct opt-in marker, without invoking CLI logout or altering the CLI profile.
An environment credential requires unsetting
the variable; disconnect reports that rather than logging out the CLI. The former SDK provider is retired.
The Messages adapter prepends a user-approved, visible Claude Code compatibility instruction; auth headers and
credential ownership remain Nexus's. No CLI runtime/user-agent or billing fingerprint is forged. See
[LLM providers](llm-providers.md#claude-direct-experimental).

Live probes accept `NEXUS_CLAUDE_DIRECT_AUTH_HOME` pointing to a separate Nexus-owned scratch login so each test's
temporary state home does not hide that login. Never copy CLI refresh tokens into this store. Run with explicit
`NEXUS_CLAUDE_DIRECT_LIVE=1` only after quota approval; the refresh probe rotates only the owned scratch grant.

## External worker providers (`claude-code`, `agy`)

No sign-in in Nexus, and no credential read: the CLI signs itself in (`claude auth login`, or run `agy` once in a
terminal). Nexus only checks that the switch is on and the CLI exists; an Antigravity sign-in is not verified until a
turn runs, and a sign-in or trust prompt ends that turn as `needs_attention` with the command to run. See
[external-workers.md](external-workers.md).

## device flow (`device.py`)

`device_flow(...)` runs RFC 8628 end to end and returns the token response.

* Requests are form-encoded, 20 s timeout, no redirects; responses over 64 KiB
  are rejected.
* The user is told `Open <verification_uri_complete or verification_uri> and enter code <user_code>`.
* Polling interval: the server's `interval`, clamped to 1 to 60 s (default 5),
  plus `extra_wait`. `authorization_pending` continues; `slow_down` adds 5 s
  (cap 60 s). `access_denied`, `authorization_declined`, `authorization_denied`
  raise "denied"; `expired_token` raises "code expired".
* Deadline: the server's `expires_in` clamped to 60 to 1800 s (default 900).

## Storage: `~/.nexus/auth.json`

`$NEXUS10_HOME` overrides `~/.nexus` (`paths.home()`; see [migrating](development.md#migrating-to-nexus)). One JSON object, one
entry per provider id; extra account credentials use their account ids as entries.

| Entry | Stored | Never stored |
| --- | --- | --- |
| `codex` | `refresh_token`, `account_id`, `residency`, and `user_id` when the token names one | access token, id token |
| `copilot` | `github_token` | n/a |
| `grok` | `refresh_token` | access token |
| `opencode`, `openai`, `groq`, `nvidia`, `opendesign` | `api_key` | an env key is not stored; a stored key wins over `$<ENV>` |
| `claude-direct` (the `claude` provider) | **separate** `claude-direct/auth.json`: owned browser tokens/expiry/identity or token-free CLI opt-in | environment and CLI-profile tokens are never copied; long-lived grants retain no refresh token |
| Extra accounts (`codex-2`, `claude-2`) | the same fields and file as their provider, under the account id | environment and CLI-profile credentials are never used |

Access tokens live in memory on the sign-in object only, except the Nexus-owned `claude-direct` browser login above.

Safety checks (`CredentialError` on failure):

* The directory is created `0700` and must be a directory owned by the user with
  no group or other bits.
* The file is opened with `O_NOFOLLOW`, must be owned by the user and have no
  group or other bits (`0600`), at most 256 KiB, and valid JSON. Invalid JSON
  says to log in again.
* Writes go to a `0600` temp file in the same directory and are renamed over
  `auth.json`.

### Locking and refresh-token rotation

`store.locked()` takes an exclusive `flock` on `auth.lock` in the same
directory, across processes. Refresh tokens rotate (the old one stops working),
so a refresh does read, token request and write inside the lock:

* codex: reads the entry, refreshes, and writes back the new `refresh_token`
  (keeping the old one if none is returned), `account_id` and `residency`.
* grok: reads the entry, refreshes, and writes only when the server returned a
  different refresh token.

Writes in `login` and `logout` also hold the lock. `read()` alone does not.

Not verified: `nexus login copilot|grok|opencode` end to end (PLAN.md, step 3).

## Tests

`tests/test_device_logins.py` plays GitHub, auth.x.ai, the Copilot API and the provider endpoints
through `httpx.MockTransport`: the copilot and grok device flows (pending, `slow_down`, denied, expired,
timeout), copilot's plan check, grok's refresh rotation and CLI-version requirement, the opencode key
paste, the `login`/`status`/`logout` commands, and the credential headers on each provider's first
request. Approving a real device code is manual.
