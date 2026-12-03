"""Customized built-in agents: the manifest, one-time cleanup, customize/reset and catalog fields."""
import json

import httpx
import pytest

from nexus import agent_overrides, agents
from nexus.server import build_app, make_runtime
from nexus.store import Store

BUILTIN = "---\ndescription: built in\n---\nBuilt-in body.\n"


def _home(tmp_path, monkeypatch):
    path = tmp_path / "home"
    monkeypatch.setenv("NEXUS10_HOME", str(path))
    return path


def _write(directory, name, text=BUILTIN):
    directory.mkdir(parents=True, exist_ok=True)
    (directory / f"{name}.md").write_text(text)


def _use_builtins(tmp_path, monkeypatch, names=("build",)):
    builtin_dir = tmp_path / "builtin_agents"
    for name in names:
        _write(builtin_dir, name)
    monkeypatch.setattr(agents, "BUILTIN_DIR", builtin_dir)
    return builtin_dir


def test_startup_cleanup_backs_up_legacy_copies_and_writes_manifest(tmp_path, monkeypatch):
    home = _home(tmp_path, monkeypatch)
    _use_builtins(tmp_path, monkeypatch)
    _write(home / "agents", "build", "stale copy")
    _write(home / "agents", "custom", "mine")

    agent_overrides.startup_cleanup()

    assert not (home / "agents" / "build.md").exists()
    assert (home / "agents" / "custom.md").read_text() == "mine"
    [backup] = (home / "backups").iterdir()
    assert backup.name.startswith("agents-")
    assert (backup / "build.md").read_text() == "stale copy"
    manifest = json.loads((home / "agents" / ".overrides.json").read_text())
    assert manifest == {"version": 1, "customized": {}}

    # Once the manifest exists, a hand-made override is the user's choice and startup leaves it alone.
    _write(home / "agents", "build", "mine now")
    agent_overrides.startup_cleanup()
    assert (home / "agents" / "build.md").read_text() == "mine now"
    assert sorted(p.name for p in (home / "backups").iterdir()) == [backup.name]


def test_startup_cleanup_creates_the_manifest_for_a_fresh_home(tmp_path, monkeypatch):
    home = _home(tmp_path, monkeypatch)
    _use_builtins(tmp_path, monkeypatch)

    agent_overrides.startup_cleanup()

    assert (home / "agents" / ".overrides.json").is_file()
    assert not (home / "backups").exists()


def test_startup_cleanup_ignores_a_malformed_manifest(tmp_path, monkeypatch):
    home = _home(tmp_path, monkeypatch)
    _use_builtins(tmp_path, monkeypatch)
    _write(home / "agents", "build", "keep me")
    (home / "agents" / ".overrides.json").write_text("not json")

    agent_overrides.startup_cleanup()

    assert (home / "agents" / "build.md").read_text() == "keep me"


def test_manifest_dot_file_is_not_an_agent(tmp_path, monkeypatch):
    home = _home(tmp_path, monkeypatch)
    _use_builtins(tmp_path, monkeypatch)
    agent_overrides.startup_cleanup()
    manifest = home / "agents" / ".overrides.json"
    assert manifest.is_file()

    found = agents.load(None)

    assert not found.problems
    assert set(found.agents) == {"build"}


def test_customize_copies_the_builtin_and_records_its_hash(tmp_path, monkeypatch):
    home = _home(tmp_path, monkeypatch)
    builtin_dir = _use_builtins(tmp_path, monkeypatch)

    agent_overrides.customize("build")

    target = home / "agents" / "build.md"
    assert target.read_bytes() == (builtin_dir / "build.md").read_bytes()
    manifest = json.loads((home / "agents" / ".overrides.json").read_text())
    entry = manifest["customized"]["build"]
    assert entry["builtin_sha256"] == agent_overrides._sha256(BUILTIN.encode())
    assert isinstance(entry["at"], int)
    assert agents.load(None).get("build").source == "global"
    with pytest.raises(FileExistsError):
        agent_overrides.customize("build")
    with pytest.raises(FileNotFoundError):
        agent_overrides.customize("nope")


def test_reset_moves_the_copy_to_a_backup_and_forgets_it(tmp_path, monkeypatch):
    home = _home(tmp_path, monkeypatch)
    _use_builtins(tmp_path, monkeypatch)
    agent_overrides.customize("build")

    moved = agent_overrides.reset("build")

    assert moved == home / "backups" / moved.parent.name / "build.md"
    assert moved.read_text() == BUILTIN
    assert not (home / "agents" / "build.md").exists()
    manifest = json.loads((home / "agents" / ".overrides.json").read_text())
    assert manifest["customized"] == {}
    assert agents.load(None).get("build").source == "builtin"
    with pytest.raises(FileNotFoundError):
        agent_overrides.reset("build")
    with pytest.raises(FileNotFoundError):
        agent_overrides.reset("nope")


def test_catalog_fields_and_outdated_when_the_builtin_changes(tmp_path, monkeypatch):
    _home(tmp_path, monkeypatch)
    builtin_dir = _use_builtins(tmp_path, monkeypatch, names=("build", "orchestrate"))

    assert agent_overrides.catalog_fields("build") == {
        "builtin": True, "customized": False, "outdated": False, "custom_path": None}
    assert agent_overrides.catalog_fields("nope") == {
        "builtin": False, "customized": False, "outdated": False, "custom_path": None}

    agent_overrides.customize("build")
    fields = agent_overrides.catalog_fields("build")
    assert fields == {"builtin": True, "customized": True, "outdated": False,
                      "custom_path": str(tmp_path / "home" / "agents" / "build.md")}

    (builtin_dir / "build.md").write_text(BUILTIN + "\nmore\n")
    assert agent_overrides.catalog_fields("build")["outdated"] is True


def test_reinit_removes_copies_and_clears_their_manifest_entries(tmp_path, monkeypatch):
    home = _home(tmp_path, monkeypatch)
    _use_builtins(tmp_path, monkeypatch)
    agent_overrides.customize("build")
    _write(home / "agents", "custom", "mine")

    names, backup = agent_overrides.reinit()

    assert names == ["build"]
    assert (backup / "build.md").is_file()
    assert (home / "agents" / "custom.md").is_file()
    assert json.loads((home / "agents" / ".overrides.json").read_text())["customized"] == {}
    assert agent_overrides.reinit() == ([], None)


def test_a_customized_file_without_a_recorded_hash_is_not_outdated(tmp_path, monkeypatch):
    home = _home(tmp_path, monkeypatch)
    _use_builtins(tmp_path, monkeypatch)
    agent_overrides.startup_cleanup()
    _write(home / "agents", "build", "hand made")

    assert agent_overrides.catalog_fields("build")["outdated"] is False


@pytest.fixture
def api(tmp_path, monkeypatch):
    _home(tmp_path, monkeypatch)
    rt = make_runtime(Store(tmp_path / "nexus.db"))
    app = build_app(rt, token="t", url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": "Bearer t"})
    events = []
    publish = rt.bus.publish
    rt.bus.publish = lambda kind, data=None, *a, **k: (events.append(kind), publish(kind, data, *a, **k))[1]
    return rt, client, events


async def test_customize_endpoint_copies_and_returns_the_agent(api, tmp_path):
    rt, client, events = api
    try:
        listing = (await client.get("/api/agent", params={"directory": str(tmp_path)})).json()
        build = next(a for a in listing["agents"] if a["name"] == "build")
        assert (build["builtin"], build["customized"], build["outdated"], build["custom_path"]) == (
            True, False, False, None)

        response = await client.post("/api/agent/build/customize", params={"directory": str(tmp_path)})
        assert response.status_code == 200
        data = response.json()
        assert data["source"] == "global" and data["prompt"]
        assert data["builtin"] is True and data["customized"] is True and data["outdated"] is False
        assert data["custom_path"] == str(tmp_path / "home" / "agents" / "build.md")
        assert (await client.get("/api/agent/build", params={"directory": str(tmp_path)})).json() == data
        assert "agents.changed" in events

        again = await client.post("/api/agent/build/customize")
        assert again.status_code == 409
        assert (await client.post("/api/agent/nope/customize")).status_code == 404
    finally:
        await client.aclose()
        await rt.shutdown()


async def test_reset_endpoint_backs_up_and_forgets(api):
    rt, client, events = api
    try:
        assert (await client.post("/api/agent/build/customize")).status_code == 200
        from pathlib import Path
        copied = Path((await client.get("/api/agent/build")).json()["path"]).read_text()
        events.clear()

        response = await client.post("/api/agent/build/reset")
        assert response.status_code == 200
        backup = Path(response.json()["backup"])
        assert backup.is_file() and backup.name == "build.md"
        assert backup.read_text() == copied
        detail = (await client.get("/api/agent/build")).json()
        assert (detail["customized"], detail["custom_path"]) == (False, None)
        assert "agents.changed" in events

        assert (await client.post("/api/agent/build/reset")).status_code == 404
        assert (await client.post("/api/agent/nope/reset")).status_code == 404
    finally:
        await client.aclose()
        await rt.shutdown()


async def test_lifespan_runs_cleanup_and_fails_open(tmp_path, monkeypatch):
    _home(tmp_path, monkeypatch)
    calls = []
    monkeypatch.setattr(agent_overrides, "startup_cleanup", lambda: calls.append("cleanup"))
    rt = make_runtime(Store(tmp_path / "nexus.db"))
    app = build_app(rt, token="t", url="http://test")
    async with app.router.lifespan_context(app):
        assert calls == ["cleanup"]

    def broken():
        raise OSError("disk gone")

    monkeypatch.setattr(agent_overrides, "startup_cleanup", broken)
    rt = make_runtime(Store(tmp_path / "nexus2.db"))
    app = build_app(rt, token="t", url="http://test")
    async with app.router.lifespan_context(app):
        pass
