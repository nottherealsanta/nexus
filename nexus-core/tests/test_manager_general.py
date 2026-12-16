from __future__ import annotations

import json

import httpx
import pytest

from nexus.manager.tools import ManagerTools, definitions
from nexus.store import Store
from nexus.tools import web_search
from nexus.tools.base import ToolError


def test_internal_manager_project_stays_hidden_after_reopen(tmp_path):
    store = Store(tmp_path / "state.db")
    manager, _ = store.project_for_path(str(tmp_path), "Manager", hidden=True)
    assert store.projects() == []
    store.close()
    reopened = Store(tmp_path / "state.db")
    assert reopened.projects() == []
    assert reopened.projects(hidden=True)[0].id == manager.id
    reopened.close()


@pytest.mark.asyncio
async def test_catalog_and_weather(monkeypatch):
    names = {item["name"] for item in definitions()}
    assert {"web_search", "weather"} <= names
    tools = ManagerTools(None)
    assert next(t for t in tools.build() if t.spec.name == "web_search").run is web_search.run

    async def handler(request):
        if "geocoding" in str(request.url):
            return httpx.Response(200, json={"results": [{"name": "London", "country": "UK", "latitude": 51.5, "longitude": -0.1}]})
        return httpx.Response(200, json={"current": {"temperature_2m": 12}, "daily": {"time": ["2026-12-16"]}})

    real_client = httpx.AsyncClient
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kwargs: real_client(transport=httpx.MockTransport(handler), **kwargs))
    result = json.loads(await tools.weather({"location": "London"}))
    assert result["location"]["name"] == "London"
    assert result["current"]["temperature_2m"] == 12
    with pytest.raises(ToolError):
        await tools.weather({"location": ""})
