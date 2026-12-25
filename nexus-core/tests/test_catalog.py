import asyncio

import pytest

from nexus.llmhub.catalog import models_for
from nexus.llmhub.hub import split_ref

CATALOG = {
    "openai": {"models": {
        "gpt-6.1-terra": {"name": "GPT-6.1 Terra", "tool_call": True, "reasoning": True, "release_date": "2026-09-01",
                          "modalities": {"output": ["text"]}, "limit": {"context": 400000, "output": 128000},
                          "reasoning_options": [{"type": "effort", "values": ["low", "high"]}], "cost": {"input": 1.25, "output": 10,
                          "tiers": [{"input": 2.5, "output": 20, "tier": {"type": "context", "size": 200000}},
                                    {"input": 5, "output": 40, "tier": {"type": "context", "size": 100000}}]}},
        "gpt-4.1": {"tool_call": True, "reasoning": False, "modalities": {"output": ["text"]}},
        "gpt-image-2": {"tool_call": True, "reasoning": True, "modalities": {"output": ["image"]}},
    }},
    "xai": {"models": {
        "grok-4.7": {"tool_call": True, "reasoning": True, "modalities": {"output": ["text"]},
                     "cost": {"input": 1, "tiers": [{"tier": {"type": "context", "size": 500000}}]}},
        "grok-old": {"tool_call": True, "status": "deprecated"},
        "grok-imagine-video": {"tool_call": False},
    }},
}


def test_codex_filters_openai_to_reasoning_gpt_text_models():
    [model] = models_for(CATALOG, "codex")
    assert (model.ref, model.context, model.efforts, model.input_cost) == ("codex/gpt-6.1-terra", 400000, ("low", "high"), 1.25)
    # Price tiers are prompt sizes, ascending, without duplicates.
    assert model.tiers == (100000, 200000)


def test_other_providers_keep_tool_calling_text_models():
    assert [m.id for m in models_for(CATALOG, "grok")] == ["grok-4.7"]
    assert models_for(CATALOG, "grok")[0].tiers == (500000,)
    assert models_for(CATALOG, "copilot") == []


def test_split_ref():
    assert split_ref("grok/grok-4.7") == ("grok", "grok-4.7")
    assert split_ref("gpt-6.1-terra") == ("codex", "gpt-6.1-terra")
    with pytest.raises(ValueError):
        split_ref("nope/x")


def test_cache_file_is_parsed_once_until_it_changes(tmp_path, monkeypatch):
    import asyncio
    import json
    import os

    from nexus.llmhub import catalog

    path = tmp_path / "models.dev.json"
    path.write_text(json.dumps(CATALOG))
    monkeypatch.setattr(catalog, "cache_path", lambda: path)
    first, source = asyncio.run(catalog.load())
    second, _ = asyncio.run(catalog.load())
    assert source.startswith("cache") and first is second
    path.write_text(json.dumps({"openai": {"models": {}}}))
    os.utime(path, ns=(path.stat().st_atime_ns, path.stat().st_mtime_ns + 1_000_000))
    third, _ = asyncio.run(catalog.load())
    assert third is not first and third == {"openai": {"models": {}}}


def test_load_reuses_the_cache_until_it_changes_or_is_refreshed(tmp_path, monkeypatch):
    import asyncio
    import json
    import os

    from nexus.llmhub import catalog

    path = tmp_path / "models.dev.json"
    path.write_text(json.dumps(CATALOG))
    monkeypatch.setattr(catalog, "cache_path", lambda: path)
    monkeypatch.setattr(catalog, "_download_failure", None)
    downloads = []

    async def download():
        downloads.append(True)
        return {"openai": {"models": {}}}

    monkeypatch.setattr(catalog, "_download", download)
    first, source = asyncio.run(catalog.load())
    assert source.startswith("cache") and first == CATALOG and downloads == []

    path.write_text(json.dumps({"openai": {"models": {"new": {}}}}))
    os.utime(path, ns=(path.stat().st_atime_ns, path.stat().st_mtime_ns + 1_000_000))
    second, _ = asyncio.run(catalog.load())
    assert second == {"openai": {"models": {"new": {}}}} and downloads == []

    third, source = asyncio.run(catalog.load(refresh=True))
    assert source.startswith("models.dev") and third == {"openai": {"models": {}}} and downloads == [True]
    fourth, _ = asyncio.run(catalog.load())
    assert fourth is third and downloads == [True]


def test_failed_download_is_negatively_cached(tmp_path, monkeypatch):
    import asyncio

    from nexus.llmhub import catalog

    monkeypatch.setattr(catalog, "cache_path", lambda: tmp_path / "missing.json")
    monkeypatch.setattr(catalog, "_download_failure", None)
    downloads = []

    async def offline():
        downloads.append(True)
        raise OSError("offline")

    monkeypatch.setattr(catalog, "_download", offline)
    for _ in range(3):
        with pytest.raises(OSError, match="unreachable and there is no cache"):
            asyncio.run(catalog.load())
    assert downloads == [True]

    # An explicit refresh is allowed to try again even inside the memo window.
    with pytest.raises(OSError, match="unreachable and there is no cache"):
        asyncio.run(catalog.load(refresh=True))
    assert downloads == [True, True]


def test_failed_download_serves_stale_cache_without_retrying(tmp_path, monkeypatch):
    import asyncio
    import json
    import os
    import time

    from nexus.llmhub import catalog

    path = tmp_path / "models.dev.json"
    path.write_text(json.dumps(CATALOG))
    old = time.time() - catalog.TTL_S - 60
    os.utime(path, (old, old))
    monkeypatch.setattr(catalog, "cache_path", lambda: path)
    monkeypatch.setattr(catalog, "_download_failure", None)
    downloads = []

    async def offline():
        downloads.append(True)
        raise OSError("offline")

    monkeypatch.setattr(catalog, "_download", offline)
    first, source = asyncio.run(catalog.load())
    second, again = asyncio.run(catalog.load())
    assert first is second and first == CATALOG
    assert source.startswith("stale cache") and again == source
    assert downloads == [True]


def test_image_input_is_memoized_until_the_cache_changes(tmp_path, monkeypatch):
    import asyncio
    import json
    import os

    from nexus.llmhub import catalog

    data = {"openai": {"models": {"gpt-vision": {
        "tool_call": True,
        "modalities": {"input": ["text", "image"], "output": ["text"]},
    }}}}
    path = tmp_path / "models.dev.json"
    path.write_text(json.dumps(data))
    monkeypatch.setattr(catalog, "cache_path", lambda: path)
    monkeypatch.setattr(catalog, "_vision_revision", catalog._VISION_UNSET)
    monkeypatch.setattr(catalog, "_vision", {})
    loads = []

    async def load():
        loads.append(True)
        return data, "cache (0 min old)"

    monkeypatch.setattr(catalog, "load", load)
    assert asyncio.run(catalog.image_input("openai/gpt-vision")) is True
    assert asyncio.run(catalog.image_input("openai/gpt-vision")) is True
    assert loads == [True]
    assert asyncio.run(catalog.image_input("openai/unknown")) is True
    assert loads == [True, True]

    os.utime(path, ns=(path.stat().st_atime_ns, path.stat().st_mtime_ns + 1_000_000))
    assert asyncio.run(catalog.image_input("openai/gpt-vision")) is True
    assert loads == [True, True, True]


def test_ledger_totals_price_a_session_from_models_dev():
    from nexus.llmhub.catalog import ledger_totals

    data = {"anthropic": {"models": {"m": {"tool_call": True, "cost": {"input": 3, "output": 15, "cache_read": 0.3}}}}}
    row = {"requests": 2, "input": 1_000_000, "cached": 400_000, "output": 100_000, "reasoning": 0}
    totals = ledger_totals(data, {"claude/m": row})
    assert totals["input"] == 1_000_000 and totals["requests"] == 2
    assert totals["cost"] == pytest.approx({"input": 1.8, "cached": 0.12, "output": 1.5, "total": 3.42})
    assert ledger_totals(data, {"claude/unknown": row})["cost"] is None


def _fake_catalog(tmp_path, monkeypatch, catalog):
    import json

    path = tmp_path / "models.dev.json"
    path.write_text(json.dumps(CATALOG))
    monkeypatch.setattr(catalog, "cache_path", lambda: path)
    return path


async def test_opendesign_discovery_is_cached_and_keyed_by_credentials(tmp_path, monkeypatch):
    from nexus.llmhub import catalog

    _fake_catalog(tmp_path, monkeypatch, catalog)
    monkeypatch.setenv("OPENDESIGN_API_KEY", "first-key")
    calls: list[str] = []

    async def discover(api_key, base_url=None, **kwargs):
        calls.append(api_key)
        await asyncio.sleep(0.02)
        return [catalog.ModelInfo("opendesign", "m1", "m1", None, None, True, (), None, None, None, None)]

    monkeypatch.setattr(catalog, "discover_opendesign", discover)
    data, _ = await catalog.load()
    one, two = await asyncio.gather(catalog.list_models(data, "opendesign"), catalog.list_models(data, "opendesign"))
    assert [m.id for m in one] == [m.id for m in two] == ["m1"]
    assert calls == ["first-key"]  # concurrent callers share one discovery
    assert len(await catalog.list_models(data, "opendesign")) == 1
    assert calls == ["first-key"]
    monkeypatch.setenv("OPENDESIGN_API_KEY", "second-key")
    assert len(await catalog.list_models(data, "opendesign")) == 1
    assert calls == ["first-key", "second-key"]
    monkeypatch.delenv("OPENDESIGN_API_KEY")
    assert await catalog.list_models(data, "opendesign") == []
