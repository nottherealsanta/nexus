from __future__ import annotations

import json

import httpx
import pytest

from nexus.manager.tools import ManagerTools, definitions
from nexus.runtime import project_json
from nexus.store import Store
from nexus.tools import web_search
from nexus.tools.base import ToolError


def test_general_existing_project_and_guards(tmp_path):
    store = Store(tmp_path / "state.db")
    general, _ = store.project_for_path(str(tmp_path), "Manager", hidden=True)
    directory = tmp_path / "repo"
    directory.mkdir()
    repo, _ = store.project_for_path(str(directory))
    assert [p.id for p in store.projects()] == [general.id, repo.id]
    assert project_json(store.project(general.id))["name"] == "General"
    assert project_json(store.project(general.id))["kind"] == "general"
    with pytest.raises(ValueError):
        store.update_project(general.id, name="Repo")
    with pytest.raises(ValueError):
        store.update_project(general.id, status="inactive")
    with pytest.raises(ValueError):
        store.reorder_project(general.id, before=repo.id)
    with pytest.raises(ValueError):
        store.reorder_project(repo.id, before=general.id)
    assert [p.id for p in store.reorder_project(repo.id, after=general.id, use_before=False)] == [general.id, repo.id]
    with pytest.raises(ValueError):
        store.delete_project(general.id)
    with pytest.raises(ValueError):
        store.unregister_project(general.id)
    store.close()
    reopened = Store(tmp_path / "state.db")
    assert reopened.projects()[0].id == general.id
    assert project_json(reopened.projects()[0])["name"] == "General"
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
