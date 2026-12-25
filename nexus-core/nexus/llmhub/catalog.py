"""Model catalog from models.dev, cached locally (PLAN.md step 3).

`load()` returns the catalog and where it came from: a fresh download, the
cache (younger than `TTL_S`), or a stale cache when the download fails. The
download is bounded in size and time. `models_for()` lists one provider's models
that can run an agent turn: text output and tool calls, not deprecated, and
not a realtime/audio/search variant (`NOT_AGENT_MODELS`).

Codex has no models.dev entry of its own. It uses the `openai` list filtered to
reasoning `gpt-*` models, and not every listed id is served by the Codex backend
(not verified per id). OpenDesign is not on models.dev either: it lists its models
live from `GET /v1/models` when connected, and fills the gaps (prices, effort
choices) from the same base model on models.dev.
"""

from __future__ import annotations

import asyncio
import json
import os
import re
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import httpx

from ..paths import home
from . import accounts
from .providers import PROVIDERS

CATALOG_URL = "https://models.dev/api.json"
TTL_S = 24 * 3600
MAX_BYTES = 64 * 1024 * 1024
# A failed download is remembered for this long, so a turn with many catalog
# lookups (and every GET /context) does not retry an unreachable models.dev.
DOWNLOAD_RETRY_S = 5 * 60
NOT_AGENT_MODELS = ("realtime", "audio", "transcribe", "tts", "search-preview", "embedding")
OPENDESIGN_MODELS_URL = "https://amr-link.open-design.ai/v1"
DISCOVERY_TTL_S = 300.0  # a listed model set is reused this long (a sign-in, account or catalog change makes a new key)
DISCOVERY_REFRESH_S = 60.0  # older than this, the cached list is returned at once and refreshed in the background
DISCOVERY_RETRY_S = 15.0  # an empty answer (usually an unreachable endpoint) is retried sooner


@dataclass(frozen=True, slots=True)
class ModelInfo:
    provider: str
    id: str
    name: str
    context: int | None
    max_output: int | None
    reasoning: bool
    efforts: tuple[str, ...]
    input_cost: float | None  # USD per million tokens
    output_cost: float | None
    cache_read_cost: float | None
    released: str | None
    # Prompt sizes where the input price rises (models.dev `cost.tiers`),
    # ascending. Clients use them to show occupancy of the next price tier.
    tiers: tuple[int, ...] = ()
    image_input: bool = False  # models.dev `modalities.input` has "image"; unknown models are treated as text-only

    @property
    def ref(self) -> str:
        return f"{self.provider}/{self.id}"


def cache_path() -> Path:
    return home() / "cache" / "models.dev.json"


async def _download() -> dict[str, Any]:
    async with httpx.AsyncClient(timeout=httpx.Timeout(30.0, connect=10.0)) as client, client.stream("GET", CATALOG_URL) as response:
        if response.status_code >= 400:
            raise OSError(f"models.dev: HTTP {response.status_code}")
        chunks, size = [], 0
        async for chunk in response.aiter_bytes():
            size += len(chunk)
            if size > MAX_BYTES:
                raise OSError("models.dev: catalog exceeds size limit")
            chunks.append(chunk)
    data = await asyncio.to_thread(json.loads, b"".join(chunks))  # multi-MB: off the loop
    if not isinstance(data, dict):
        raise TypeError("models.dev: catalog is not an object")
    return data


# The parsed cache file, keyed by path, mtime and size. Parsing the multi-MB file
# takes hundreds of milliseconds, so it runs on a thread, and context, draft context and
# image checks all read it; callers treat the returned catalog as read-only.
_parsed: tuple[tuple[str, int | None, int | None], dict[str, Any]] | None = None


def _identity(path: Path) -> tuple[str, int | None, int | None]:
    """The cache file's version; a missing file has its own key so a later one invalidates."""
    try:
        st = path.stat()
    except OSError:
        return (str(path), None, None)
    return (str(path), st.st_mtime_ns, st.st_size)


def _read_cache(path: Path) -> dict[str, Any]:
    global _parsed
    key = _identity(path)
    if _parsed is None or _parsed[0] != key:
        _parsed = (key, json.loads(path.read_bytes()))
    return _parsed[1]


def _remember(path: Path, data: dict[str, Any]) -> None:
    """Cache the data we just downloaded, before it is read back from disk."""
    global _parsed
    _parsed = (_identity(path), data)


# A recent download failure: (cache identity, expiry on the monotonic clock, error).
_download_failure: tuple[tuple[str, int | None, int | None], float, BaseException] | None = None


def _recent_failure(key: tuple[str, int | None, int | None]) -> BaseException | None:
    global _download_failure
    if _download_failure is None:
        return None
    failed_key, deadline, error = _download_failure
    if failed_key != key or time.monotonic() >= deadline:
        _download_failure = None  # a changed cache or an expiry may try again
        return None
    return error


def _note_failure(key: tuple[str, int | None, int | None], error: BaseException) -> None:
    global _download_failure
    _download_failure = (key, time.monotonic() + DOWNLOAD_RETRY_S, error)


# One download per event loop: concurrent lookups wait for the first instead of
# each starting their own (the loop changes only in tests, which run in sequence).
_lock: asyncio.Lock | None = None
_lock_loop: asyncio.AbstractEventLoop | None = None


def _loop_lock() -> asyncio.Lock:
    global _lock, _lock_loop
    loop = asyncio.get_running_loop()
    if _lock is None or _lock_loop is not loop:
        _lock, _lock_loop = asyncio.Lock(), loop
    return _lock


async def _fallback(path: Path, age: float | None, error: BaseException) -> tuple[dict[str, Any], str]:
    if age is None:
        raise OSError(f"models.dev is unreachable and there is no cache: {error}") from error
    return await asyncio.to_thread(_read_cache, path), f"stale cache ({int(age // 3600)} h old; download failed: {error})"


async def load(*, refresh: bool = False) -> tuple[dict[str, Any], str]:
    path = cache_path()
    key = _identity(path)
    try:
        age: float | None = time.time() - path.stat().st_mtime
    except OSError:
        age = None
    if not refresh and age is not None and age < TTL_S:
        if _parsed is not None and _parsed[0] == key:
            return _parsed[1], f"cache ({int(age // 60)} min old)"
        try:
            return await asyncio.to_thread(_read_cache, path), f"cache ({int(age // 60)} min old)"
        except ValueError:
            age = None  # corrupt cache: download instead

    if not refresh and (error := _recent_failure(key)) is not None:
        return await _fallback(path, age, error)

    async with _loop_lock():
        if not refresh:
            # Another task may have refreshed the file while this one waited.
            key = _identity(path)
            try:
                age = time.time() - path.stat().st_mtime
            except OSError:
                age = None
            if age is not None and age < TTL_S:
                if _parsed is not None and _parsed[0] == key:
                    return _parsed[1], f"cache ({int(age // 60)} min old)"
                try:
                    return await asyncio.to_thread(_read_cache, path), f"cache ({int(age // 60)} min old)"
                except ValueError:
                    age = None
            if (error := _recent_failure(key)) is not None:
                return await _fallback(path, age, error)
        try:
            data = await _download()
        except (OSError, ValueError, TypeError, httpx.HTTPError) as exc:
            _note_failure(key, exc)
            return await _fallback(path, age, exc)
        path.parent.mkdir(parents=True, exist_ok=True)
        temp = path.with_suffix(".tmp")
        await asyncio.to_thread(lambda: temp.write_text(json.dumps(data)))
        os.replace(temp, path)
        _remember(path, data)
        return data, "models.dev (downloaded now)"


async def warm() -> None:
    """Load the catalog off the turn path; a startup hook may run this as a background task."""
    try:
        await load()
    except (OSError, ValueError, TypeError, httpx.HTTPError):
        pass


def _efforts(entry: dict[str, Any]) -> tuple[str, ...]:
    for option in entry.get("reasoning_options") or []:
        if isinstance(option, dict) and option.get("type") == "effort":
            return tuple(str(v) for v in option.get("values") or [])
    return ()


def _tiers(entry: dict[str, Any]) -> tuple[int, ...]:
    """Prompt sizes where the price rises, from models.dev `cost.tiers`."""
    cost = entry.get("cost")
    tiers = cost.get("tiers") if isinstance(cost, dict) else None
    out: set[int] = set()
    for tier in tiers or []:
        if not isinstance(tier, dict):
            continue
        boundary = tier.get("tier")
        size = boundary.get("size") if isinstance(boundary, dict) else None
        if isinstance(size, int) and not isinstance(size, bool) and size > 0:
            out.add(size)
    return tuple(sorted(out))


def _direct_efforts(model: str) -> tuple[str, ...]:
    from .anthropic_policy import thinking_policy

    return thinking_policy(model).efforts


def models_for(catalog: dict[str, Any], provider_id: str) -> list[ModelInfo]:
    if provider_id == "claude-code":
        from dataclasses import replace
        return [replace(m, provider=provider_id, name="PTY · " + m.name, input_cost=None, output_cost=None,
                        cache_read_cost=None, image_input=False) for m in models_for(catalog, "claude")]
    if provider_id == "agy":
        return []  # dynamic CLI list, never invented aliases
    base = provider_id if provider_id in PROVIDERS else accounts.find_base(provider_id) or provider_id
    info = PROVIDERS[base]
    if base == "mock":
        from ..mock.scenarios import CATALOG

        return [
            ModelInfo("mock", name, scenario.summary, 200000, 8192, True, ("low", "medium", "high"), 0.0, 0.0, 0.0, None)
            for name, scenario in sorted(CATALOG.items())
        ]
    entries = (catalog.get(info.catalog_id) or {}).get("models") or {}
    out: list[ModelInfo] = []
    for model_id, entry in entries.items():
        if not isinstance(entry, dict) or not entry.get("tool_call") or entry.get("status") == "deprecated":
            continue
        if "text" not in ((entry.get("modalities") or {}).get("output") or ["text"]):
            continue
        if any(word in model_id for word in NOT_AGENT_MODELS):
            continue
        if base == "codex" and not (model_id.startswith("gpt-") and entry.get("reasoning")):
            continue
        limit, cost = entry.get("limit") or {}, entry.get("cost") or {}
        out.append(
            ModelInfo(
                provider=provider_id,
                id=model_id,
                name=str(entry.get("name") or model_id),
                context=limit.get("context"),
                max_output=limit.get("output"),
                reasoning=bool(entry.get("reasoning")),
                efforts=_direct_efforts(model_id) if base == "claude" else _efforts(entry),
                input_cost=cost.get("input"),
                output_cost=cost.get("output"),
                cache_read_cost=cost.get("cache_read"),
                released=entry.get("release_date"),
                tiers=_tiers(entry),
                image_input="image" in ((entry.get("modalities") or {}).get("input") or []),
            )
        )
    out.sort(key=lambda m: (m.released or "", m.id), reverse=True)
    return out


_VISION_UNSET = object()
_vision_revision: Any = _VISION_UNSET
_vision: dict[str, bool] = {}


async def image_input(ref: str) -> bool:
    """Whether the catalog says this model takes images, memoized until the cache file changes.

    Unknown models count as yes: a provider that refuses says so, and silently hiding an image
    from a model that could read it is worse.
    """
    global _vision_revision
    revision = _identity(cache_path())
    if revision != _vision_revision:
        _vision_revision = revision
        _vision.clear()
    if ref in _vision:
        return _vision[ref]
    try:
        from .hub import split_ref

        provider, model_id = split_ref(ref)
        data, _ = await load()
        info = next((item for item in models_for(data, provider) if item.id == model_id), None)
    except (OSError, ValueError, TypeError, KeyError):
        result = True
    else:
        result = True if info is None else info.image_input
    _vision[ref] = result
    return result


OPENDESIGN_EFFORTS = ("low", "medium", "high", "max")
OPENDESIGN_CATALOG_PREFERENCE = ("deepseek", "opencode-go", "opencode")


def _opendesign_base_ids(model_id: str) -> list[str]:
    """OpenDesign ids without deployment suffixes (`-eco`, `-1214` date tags)."""
    date_stripped = re.sub(r"-\d{4}$", "", model_id)
    base = re.sub(r"-eco$", "", date_stripped)
    out: list[str] = []
    for candidate in (base, date_stripped, model_id):
        if candidate and candidate not in out:
            out.append(candidate)
    return out


def _catalog_rank(entry: dict[str, Any]) -> tuple[int, int, int, int, int]:
    return (
        int(bool(_efforts(entry))),
        int(isinstance(entry.get("limit"), dict)),
        int(isinstance(entry.get("cost"), dict)),
        int(bool((entry.get("modalities") or {}).get("input"))),
        int(bool(entry.get("tool_call"))),
    )


def _opendesign_catalog_entry(catalog_data: dict[str, Any], model_id: str) -> dict[str, Any] | None:
    """The models.dev entry for an OpenDesign model, matched by its base id."""
    for candidate in _opendesign_base_ids(model_id):
        for provider_id in OPENDESIGN_CATALOG_PREFERENCE:
            models = (catalog_data.get(provider_id) or {}).get("models") or {}
            entry = models.get(candidate)
            if isinstance(entry, dict):
                return entry
        matches: list[tuple[str, dict[str, Any]]] = []
        for provider_id, provider in catalog_data.items():
            if not isinstance(provider, dict):
                continue
            entry = (provider.get("models") or {}).get(candidate)
            if isinstance(entry, dict):
                matches.append((str(provider_id), entry))
        if matches:
            return max(matches, key=lambda item: (_catalog_rank(item[1]), item[0]))[1]
    return None


def _positive_int(value: Any) -> int | None:
    return value if isinstance(value, int) and not isinstance(value, bool) and value > 0 else None


async def discover_opendesign(api_key: str, base_url: str | None = None, *,
                             client: httpx.AsyncClient | None = None,
                             catalog_data: dict[str, Any] | None = None) -> list[ModelInfo]:
    """Models the OpenDesign API lists (`GET /v1/models`, OpenAI list format).

    Context, output limit, image input and reasoning come from the API entry when
    present, otherwise from the matching models.dev base model (also prices and
    effort choices, limited to the values the endpoint accepts).
    """
    if catalog_data is None:
        try:
            catalog_data, _ = await load()
        except (OSError, ValueError, TypeError, httpx.HTTPError):
            catalog_data = {}
    base_url = base_url or OPENDESIGN_MODELS_URL
    own = client or httpx.AsyncClient(timeout=httpx.Timeout(5.0, connect=2.0))
    try:
        response = await own.get(f"{base_url.rstrip('/')}/models",
                                 headers={"authorization": f"Bearer {api_key}"})
        response.raise_for_status()
        entries = response.json().get("data") or []
    except (httpx.HTTPError, ValueError, AttributeError):
        return []
    finally:
        if client is None:
            await own.aclose()
    out: list[ModelInfo] = []
    for e in entries:
        if not isinstance(e, dict) or not e.get("id") or "embed" in str(e["id"]).lower():
            continue
        model_id = str(e["id"])
        match = _opendesign_catalog_entry(catalog_data, model_id) or {}
        architecture = e.get("architecture") if isinstance(e.get("architecture"), dict) else {}
        metadata = e.get("metadata") if isinstance(e.get("metadata"), dict) else {}
        limit = match.get("limit") if isinstance(match.get("limit"), dict) else {}
        cost = match.get("cost") if isinstance(match.get("cost"), dict) else {}
        modalities = match.get("modalities") if isinstance(match.get("modalities"), dict) else {}
        inputs = architecture.get("input_modalities")
        direct_reasoning = e.get("supports_reasoning") if isinstance(e.get("supports_reasoning"), bool) else None
        reasoning = direct_reasoning if direct_reasoning is not None else bool(match.get("reasoning"))
        efforts = tuple(v for v in _efforts(match) if v in OPENDESIGN_EFFORTS)
        if not reasoning or direct_reasoning is False:
            efforts = ()
        elif not efforts and direct_reasoning is True:
            efforts = OPENDESIGN_EFFORTS
        context = _positive_int(e.get("context_length")) or _positive_int(metadata.get("context_limit"))
        max_output = _positive_int(e.get("max_completion_tokens")) or _positive_int(metadata.get("output_budget"))
        image_input = ("image" in inputs if isinstance(inputs, list)
                       else "image" in (modalities.get("input") or []))
        out.append(ModelInfo(
            "opendesign",
            model_id,
            model_id,
            context if context is not None else limit.get("context"),
            max_output if max_output is not None else limit.get("output"),
            reasoning,
            efforts,
            cost.get("input"),
            cost.get("output"),
            cost.get("cache_read"),
            match.get("release_date"),
            _tiers(match) if match else (),
            image_input,
        ))
    out.sort(key=lambda m: m.id)
    return out


_discovery_cache: dict[tuple[Any, ...], tuple[float, list[ModelInfo]]] = {}
_discovery_inflight: dict[tuple[Any, ...], asyncio.Task[list[ModelInfo]]] = {}
_discovery_loop: asyncio.AbstractEventLoop | None = None


def _discover_task(key: tuple[Any, ...], api_key: str,
                   catalog_data: dict[str, Any]) -> asyncio.Task[list[ModelInfo]]:
    global _discovery_loop
    loop = asyncio.get_running_loop()
    if _discovery_loop is not loop:
        _discovery_loop = loop
        _discovery_inflight.clear()
    task = _discovery_inflight.get(key)
    if task is not None and not task.done():
        return task

    async def run() -> list[ModelInfo]:
        found = await discover_opendesign(api_key, catalog_data=catalog_data)
        if _discovery_inflight.get(key) is asyncio.current_task():
            now = time.monotonic()
            for old in [k for k, v in _discovery_cache.items() if k != key and now - v[0] >= DISCOVERY_TTL_S]:
                _discovery_cache.pop(old, None)
            _discovery_cache[key] = (now, found)
        return found

    task = asyncio.create_task(run())
    _discovery_inflight[key] = task

    def finished(done: asyncio.Task[list[ModelInfo]]) -> None:
        if _discovery_inflight.get(key) is done:
            _discovery_inflight.pop(key, None)
        if not done.cancelled():
            done.exception()  # consumed here: a background refresh's failure must not warn

    task.add_done_callback(finished)
    return task


async def _discover_cached(provider_id: str, api_key: str, catalog_data: dict[str, Any]) -> list[ModelInfo]:
    """One provider's live model list, cached by credential, catalog file and account.

    The first listing waits; a cached listing returns at once and refreshes in the background when
    older than DISCOVERY_REFRESH_S. Signing out, a new key, another account or a changed catalog
    file gives another key, so stale credentials or models are never served.
    """
    key = (provider_id, api_key, str(cache_path()), _identity(cache_path()), id(catalog_data))
    entry = _discovery_cache.get(key)
    if entry is not None:
        age = time.monotonic() - entry[0]
        ttl = DISCOVERY_TTL_S if entry[1] else DISCOVERY_RETRY_S
        if age < ttl:
            if age >= DISCOVERY_REFRESH_S:
                _discover_task(key, api_key, catalog_data)
            return list(entry[1])
    return list(await asyncio.shield(_discover_task(key, api_key, catalog_data)))


async def list_models(data: dict[str, Any], provider_id: str) -> list[ModelInfo]:
    """`models_for`, plus the providers that list their models themselves."""
    if provider_id == "agy":
        from ..workers.registry import agy_models
        return [ModelInfo("agy", mid, "ACP · " + mid, None, None, True, (), None, None, None, None)
                for mid in await agy_models()]
    if accounts.find_base(provider_id) == "opendesign":
        from dataclasses import replace

        from .hub import sign_in

        auth = sign_in(provider_id)
        if not auth.logged_in():
            return []
        headers = await auth.headers()
        found = await _discover_cached(provider_id, headers["authorization"].removeprefix("Bearer "), data)
        return [replace(m, provider=provider_id) for m in found]
    return models_for(data, provider_id)


def ledger_totals(data: dict[str, Any], models: dict[str, dict[str, int]]) -> dict[str, Any]:
    """Session token totals and their models.dev cost (USD) from the per-model spend ledger.

    `input` counts every prompt token, `cached` the cache-read part of it, so uncached input is `input - cached`.
    Output includes reasoning. Prices are the base rates (cache writes and context tiers are not in the ledger).
    """
    total = {"input": 0, "cached": 0, "output": 0, "reasoning": 0, "requests": 0}
    cost: dict[str, float] = {"input": 0.0, "cached": 0.0, "output": 0.0}
    known = True
    for ref, row in models.items():
        for key in total:
            total[key] += int(row.get(key) or 0)
        try:
            from .hub import split_ref
            provider, model_id = split_ref(ref)
            info = next((m for m in models_for(data, provider) if m.id == model_id), None)
        except (ValueError, TypeError, KeyError):
            info = None
        if info is None or info.input_cost is None or info.output_cost is None:
            known = False
            continue
        price = {"input": info.input_cost, "output": info.output_cost, "cache_read": info.cache_read_cost}
        read = int(row.get("cached") or 0)
        cost["input"] += max(0, int(row.get("input") or 0) - read) * price["input"] / 1e6
        cost["cached"] += read * (price.get("cache_read") if price.get("cache_read") is not None else price["input"]) / 1e6
        cost["output"] += int(row.get("output") or 0) * price["output"] / 1e6
    return {**total, "cost": ({**cost, "total": sum(cost.values())} if known else None)}
