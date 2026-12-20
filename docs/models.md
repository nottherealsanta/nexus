# Models

`nexus/llmhub/catalog.py` reads the [models.dev](https://models.dev) catalog and
lists, per provider, the models that can run an agent turn. `llmhub/hub.py`
and `cli.py` turn a `provider/model` reference into a provider and a model id.

## Catalog: download, cache, fallback

| Item | Value |
| --- | --- |
| URL | `https://models.dev/api.json` |
| Cache file | `~/.nexus/cache/models.dev.json` (`$NEXUS10_HOME/cache/...`) |
| TTL | 24 h (`TTL_S`), measured from the file's mtime |
| Download limits | 30 s total, 10 s connect, 64 MiB (`MAX_BYTES`) |

`load(refresh=False)` returns `(catalog, source)`:

| Situation | Result | `source` text |
| --- | --- | --- |
| Cache younger than TTL, no `refresh` | Cache (a corrupt cache file counts as missing) | `cache (N min old)` |
| Cache old or missing, or `refresh=True` | Download, then write the cache (temp file + rename) | `models.dev (downloaded now)` |
| Download fails, a cache exists (any age) | Stale cache | `stale cache (N h old; download failed: ...)` |
| Download fails, no cache | `OSError("models.dev is unreachable and there is no cache: ...")` | n/a |

A cache read is parsed once and kept in memory until the file's mtime or size
changes, so context, draft-context and image-input checks do not re-parse the
multi-MB file on Core's event loop. Callers treat the returned catalog as read-only.
`load()` reuses that memo while the cache is within its TTL, so repeated calls
(image-input checks, context windows, `/api/models`) neither parse the file nor
download it again; `refresh=True` still downloads.

A failed download is remembered for five minutes (`DOWNLOAD_RETRY_S`), per cache
file version. Instances in that window serve the stale cache, or raise the same
`OSError` when there is none, without contacting models.dev again; an explicit
refresh bypasses the memo. Image-input capability is likewise memoized per model
until the cache file changes.

`warm()` loads the catalog off the turn path. A daemon startup hook may run it as
a background task (`asyncio.create_task(catalog.warm())`), which does not delay
readiness.

Download failures that trigger the fallback: `OSError` (HTTP status >= 400, too
large), `ValueError`, `TypeError` (not a JSON object), `httpx.HTTPError`.

`nexus models [provider] [--all] [--refresh]` prints the source line first, then
one block per provider. Without `--all`, providers that are not connected show
only a "not connected" line.

## Which models are listed

`models_for(catalog, provider_id)` reads `catalog[<models.dev id>]["models"]`
(ids in [llm-providers.md](llm-providers.md)) and keeps an entry only if all of
these hold:

1. It is an object with a truthy `tool_call`.
2. `status` is not `"deprecated"`.
3. `modalities.output` includes `"text"` (a missing list counts as text).
4. The model id contains none of `NOT_AGENT_MODELS`:
   `realtime`, `audio`, `transcribe`, `tts`, `search-preview`, `embedding`
   (substring match).
5. For `codex` only: the id starts with `gpt-` and `reasoning` is truthy.
   Codex has no models.dev entry of its own; it uses the `openai` list. Not every
   listed id is served by the Codex backend (not verified per id).

The result is sorted by `released` then `id`, newest first.

`list_models` is `models_for`, except `opendesign` (when connected), which ignores the catalog and lists model ids from `GET https://amr-link.open-design.ai/v1/models` with the stored API key (ids containing `embed` are left out); when not connected it returns nothing. Those rows have no context window, prices or reasoning efforts. `mock` lists its built-in scenarios when `NEXUS10_DEV` is set.

## `ModelInfo`

Frozen dataclass.

| Field | Source in the models.dev entry | Notes |
| --- | --- | --- |
| `provider` | the Nexus provider id | e.g. `grok` |
| `id` | the key in `models` | |
| `name` | `name` | falls back to `id` |
| `context` | `limit.context` | tokens, may be `None` |
| `max_output` | `limit.output` | tokens, may be `None` |
| `reasoning` | `reasoning` | bool |
| `efforts` | `reasoning_options` entry with `type == "effort"`, its `values` | empty tuple if none |
| `input_cost` | `cost.input` | USD per million tokens |
| `output_cost` | `cost.output` | USD per million tokens |
| `cache_read_cost` | `cost.cache_read` | USD per million tokens |
| `tiers` | each `cost.tiers[].tier.size` with `type == "context"` | ascending prompt sizes where the input price rises; empty if none |
| `released` | `release_date` | string |
| `image_input` | `"image"` in `modalities.input` | false when unknown, including OpenDesign; tool-result images are skipped for text-only models |
| `ref` (property) | | `"{provider}/{id}"` |

In `nexus models`, the reasoning column shows the effort values, else `yes` or `no`.

## Model references

A model is named `provider/model`, for example `grok/grok-4.7`.

`claude/…` selects experimental native Anthropic Messages using a Claude subscription OAuth token. The retired
Agent SDK provider is no longer listed. Both clients show the same unprefixed Anthropic model names; the `claude` label
distinguishes the transport without a redundant `Direct ·` model-name prefix. Effort ladders come from
the adapter's model-specific thinking policy rather than unrelated provider metadata. See
[LLM providers](llm-providers.md#claude-direct-experimental).

`hub.split_ref(ref)`:

* `grok/grok-4.7` returns `("grok", "grok-4.7")`. Only the first `/` splits, so a
  model id may itself contain `/`.
* No `/` means codex: `gpt-6.1-terra` returns `("codex", "gpt-6.1-terra")`.
* An unknown provider before the `/` raises `ValueError` listing the known ones.
* `claude-code/…` and `agy/…` are external-worker refs ([external-workers.md](external-workers.md)): valid only for child
  sessions while their `[workers]` switch is on. `claude-code` lists models.dev `anthropic` ids; `agy` lists what
  `agy models` prints (bounded, cached 60 s). Neither is ever a root or Manager model.

`hub.provider_for(ref)` returns `(provider, model_id)` where the provider comes
from `providers.make(provider_id, SIGN_INS[provider_id]())`.
`hub.connected()` lists provider ids (in table order) whose sign-in reports
`logged_in()`, then each external-worker provider that is switched on and whose CLI is found (no CLI is looked for while off).

## No default model

There is no product-wide default model and no provider fallback. Unless a model is given for the new session, a new root
session uses the model last selected for its agent, then the agent's configured model, then the last model selected anywhere
([daemon.md](daemon.md#model-selection)). If none applies, clients show "Select
a model" in the composer's model slot (accent colour; a session stored without a model shows its newest request's model instead). Neither client opens the model picker automatically at launch. A new-session draft starts with the agent last selected for a root session (`GET /api/draft/agent`, `build` when none) and then that agent's remembered model (`GET /api/model/last?agent=`); Rune does this each time the new-session view opens, and at launch when no session exists to open, where it also focuses the composer (the TUI still starts the draft with `build`). Sending a new session without a model keeps the draft, opens the picker and says "Pick a model first". Providers carry no suggested model either; pickers list the catalog.

Onboarding's first Agents row chooses the session model from connected providers and remembers it for the selected default agent and globally, before a session exists. When the model lists efforts the tour offers an effort choice too. These are remembered selections, not a `defaults.model` setting.

The chosen model id is not checked against the catalog; the provider rejects an
unknown one.

In the **Change model** picker, Tab toggles the highlighted model's favorite
star. Stars occupy a dedicated column to the left so favorite and non-favorite
model names start at the same position in both clients.
