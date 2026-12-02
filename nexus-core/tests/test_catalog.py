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


def test_ledger_totals_price_a_session_from_models_dev():
    from nexus.llmhub.catalog import ledger_totals

    data = {"anthropic": {"models": {"m": {"tool_call": True, "cost": {"input": 3, "output": 15, "cache_read": 0.3}}}}}
    row = {"requests": 2, "input": 1_000_000, "cached": 400_000, "output": 100_000, "reasoning": 0}
    totals = ledger_totals(data, {"claude/m": row})
    assert totals["input"] == 1_000_000 and totals["requests"] == 2
    assert totals["cost"] == pytest.approx({"input": 1.8, "cached": 0.12, "output": 1.5, "total": 3.42})
    assert ledger_totals(data, {"claude/unknown": row})["cost"] is None
