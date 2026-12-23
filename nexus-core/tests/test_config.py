from pathlib import Path

import pytest
from conftest import remembering

from nexus.config import ConfigConflict, ConfigFile


def test_usage_refresh_interval_config(tmp_path: Path) -> None:
    config = ConfigFile(tmp_path / "config.toml")
    assert config.read()["values"]["usage"]["refresh_minutes"] == 10
    result = config.patch(config.read()["revision"], {"usage.refresh_minutes": 25}, [])
    assert result["values"]["usage"]["refresh_minutes"] == 25
    for value in (0, 1441, True, 1.5):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], {"usage.refresh_minutes": value}, [])


def test_defaults_and_invalid_keys(tmp_path: Path) -> None:
    path = tmp_path / "config.toml"
    config = ConfigFile(path)
    assert config.read()["values"]["defaults"]["permission"] == "allow"
    path.write_text('[defaults]\nmodel = "codex/example"\npermission = 3\n')
    result = config.read()
    assert "model" not in result["values"]["defaults"]
    assert result["values"]["defaults"]["permission"] == "allow"
    assert result["errors"] == ["defaults.model: unknown setting", "defaults.permission: invalid value"]


def test_agent_model_pools_round_trip_and_validation(tmp_path: Path) -> None:
    config = ConfigFile(tmp_path / "config.toml")
    models = {"scout": ["codex/one", "copilot/two"]}
    result = config.patch(config.read()["revision"], {"agents.models": models}, [])
    assert result["values"]["agents"]["models"] == models
    for bad in ({"scout": []}, {"scout": ["codex/one", "codex/one"]},
                {"scout": ["unknown/model"]}, {"scout": ["codex/"]}, {"Bad Name": ["codex/x"]}):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], {"agents.models": bad}, [])
    assert config.read()["values"]["agents"]["models"] == models


def test_patch_preserves_comments_and_rejects_stale_revision(tmp_path: Path) -> None:
    path = tmp_path / "config.toml"
    path.write_text('# keep me\n[defaults]\neffort = "low" # effort comment\n')
    config = ConfigFile(path)
    revision = config.read()["revision"]
    config.patch(revision, {"defaults.effort": "high"}, [])
    assert "# keep me" in path.read_text()
    assert "# effort comment" in path.read_text()
    with pytest.raises(ConfigConflict):
        config.patch(revision, {"defaults.effort": "lost"}, [])
    assert config.read()["values"]["defaults"]["effort"] == "high"


def test_workers_settings_read_and_write_the_old_zmx_alias(tmp_path: Path) -> None:
    path = tmp_path / "config.toml"
    path.write_text('[zmx]\nclaude_backend = "zmx"\nantigravity = true\n')
    config = ConfigFile(path)
    state = config.read()
    assert state["values"]["workers"] == {"claude_backend": "cli", "antigravity": True}
    assert state["values"]["zmx"] == {"claude_backend": "zmx", "antigravity": True}

    with pytest.raises(ValueError, match="no longer available"):
        config.patch(state["revision"], {"zmx.claude_backend": "zmx"}, [])
    result = config.patch(state["revision"], {"workers.antigravity": False}, [])
    assert result["values"]["workers"] == {"claude_backend": "cli", "antigravity": False}
    assert result["values"]["zmx"] == {"claude_backend": "zmx", "antigravity": False}


def test_patch_validates_all_before_writing(tmp_path: Path) -> None:
    config = ConfigFile(tmp_path / "config.toml")
    with pytest.raises(ValueError):
        config.patch(config.read()["revision"], {"defaults.effort": "new", "defaults.permission": "bad"}, [])
    assert not config.path.exists()


async def test_api_conflicts_and_notifies(tmp_path: Path, monkeypatch) -> None:
    import asyncio

    import httpx

    from nexus.server import build_app, make_runtime
    from nexus.store import Store

    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    runtime = make_runtime(remembering(Store(tmp_path / "store.db"), "example/model"))
    app = build_app(runtime, token="token", url="http://test")
    async with app.router.lifespan_context(app), httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                                 headers={"authorization": "Bearer token"}) as client:
        state = (await client.get("/api/config")).json()
        assert state["schema"]["defaults.permission"]["enum"] == ["allow", "ask"]
        sub = runtime.bus.open()
        body = {"expected_revision": state["revision"], "set": {"defaults.effort": "a"}}
        first, second = await asyncio.gather(client.patch("/api/config", json=body),
                                             client.patch("/api/config", json=body))
        assert sorted([first.status_code, second.status_code]) == [200, 409]
        event = await asyncio.wait_for(sub.get(), 1)
        assert event["type"] == "config.changed"
        assert event["data"]["revision"] == (await client.get("/api/config")).json()["revision"]
        config_path = tmp_path / "home" / "config.toml"
        config_path.write_text('[defaults]\neffort = "external"\n')
        event = await asyncio.wait_for(sub.get(), 3)
        assert event["type"] == "config.changed"
        assert event["data"]["revision"] == (await client.get("/api/config")).json()["revision"]
        sub.close()


async def test_session_defaults_and_explicit_overrides(tmp_path: Path, monkeypatch) -> None:
    import httpx

    from nexus.server import build_app, make_runtime
    from nexus.store import Store

    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    (home / "config.toml").write_text('[defaults]\npermission = "ask"\nagent = "orchestrate"\neffort = "high"\n[tools]\ndisabled = ["bash"]\n')
    runtime = make_runtime(remembering(Store(tmp_path / "store.db"), "codex/model"))
    app = build_app(runtime, token="token", url="http://test")
    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                                 headers={"authorization": "Bearer token"}) as client:
        created = await client.post("/api/session", json={"directory": str(tmp_path)})
        assert created.status_code == 200, created.text
        session = created.json()
        assert (session["permission"], session["agent"], session["effort"], session["disabled_tools"]) == (
            "ask", "orchestrate", "high", ["bash"])
        created = await client.post("/api/session", json={"directory": str(tmp_path), "permission": "allow",
                                                           "disabled_tools": [], "agent": "build"})
        assert created.status_code == 200, created.text
        assert created.json()["permission"] == "allow"
        assert created.json()["disabled_tools"] == []
        assert created.json()["agent"] == "build"


async def test_provider_login_and_signout(tmp_path: Path, monkeypatch) -> None:
    import asyncio

    import httpx

    from nexus.llmhub.auth import SIGN_INS
    from nexus.server import build_app, make_runtime
    from nexus.store import Store

    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    done = asyncio.Event()

    class FakeAuth:
        methods = ("device",)

        async def login(self, method, notify):
            notify("Open https://example.test/device and enter code AB-123")
            await done.wait()

        def logout(self):
            pass

    monkeypatch.setitem(SIGN_INS, "codex", FakeAuth)
    runtime = make_runtime(remembering(Store(tmp_path / "store.db"), "codex/model"))
    app = build_app(runtime, token="token", url="http://test")
    async with app.router.lifespan_context(app), httpx.AsyncClient(
        transport=httpx.ASGITransport(app=app), base_url="http://test",
        headers={"authorization": "Bearer token"},
    ) as client:
        assert (await client.post("/api/provider/codex/login", json={})).status_code == 202
        await asyncio.sleep(0)
        state = (await client.get("/api/provider/codex/login")).json()
        assert state["status"] == "pending" and "AB-123" in state["message"]
        assert (state["verification_uri"], state["user_code"]) == ("https://example.test/device", "AB-123")
        assert (await client.post("/api/provider/codex/login", json={})).status_code == 409
        done.set()
        await asyncio.sleep(0)
        done_state = (await client.get("/api/provider/codex/login")).json()
        assert done_state["status"] == "connected" and done_state["user_code"] is None
        assert (await client.delete("/api/provider/codex/login")).status_code == 204
        assert (await client.get("/api/provider/codex/login")).json()["status"] == "idle"


async def test_provider_browser_login_hands_the_url_to_the_client(tmp_path: Path, monkeypatch) -> None:
    import asyncio

    import httpx

    from nexus.llmhub.auth import SIGN_INS
    from nexus.server import build_app, make_runtime
    from nexus.store import Store

    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    done = asyncio.Event()

    class FakeAuth:
        methods = ("browser", "device")

        async def login(self, method, notify, browser_open=None):
            assert method == "browser"
            assert browser_open("https://example.test/authorize?state=s1")
            await done.wait()

        def logout(self):
            pass

    monkeypatch.setitem(SIGN_INS, "codex", FakeAuth)
    runtime = make_runtime(remembering(Store(tmp_path / "store.db"), "codex/model"))
    app = build_app(runtime, token="token", url="http://test")
    async with app.router.lifespan_context(app), httpx.AsyncClient(
        transport=httpx.ASGITransport(app=app), base_url="http://test",
        headers={"authorization": "Bearer token"},
    ) as client:
        response = await client.post("/api/provider/codex/login", json={"method": "browser"})
        assert response.status_code == 202
        await asyncio.sleep(0)
        state = (await client.get("/api/provider/codex/login")).json()
        assert state["status"] == "pending"
        assert state["verification_uri"] == "https://example.test/authorize?state=s1"
        assert state.get("user_code") is None and state["message"].startswith("Open https://example.test/")
        done.set()
        await asyncio.sleep(0)
        assert (await client.get("/api/provider/codex/login")).json()["status"] == "connected"
        # A method the provider does not list names the ones it does.
        bad = await client.post("/api/provider/codex/login", json={"method": "cli"})
        assert bad.status_code == 400 and "browser, device" in bad.json()["error"]


def test_import_mcp_preserves_dialects_and_existing_file(tmp_path: Path) -> None:
    import json

    import tomlkit

    from nexus.config import import_mcp

    source = tmp_path / "mcp.json"
    source.write_text(json.dumps({"mcpServers": {"local": {"command": "foo", "env": {"TOKEN": "secret"}}},
                                  "context_servers": {"remote": {"url": "https://example.test"}}}))
    path = tmp_path / "config.toml"
    path.write_text('# keep\n[defaults]\neffort = "low"\n')
    config = ConfigFile(path)
    assert import_mcp(source, config) == ["local", "remote"]
    parsed = tomlkit.parse(path.read_text())
    assert parsed["mcp"]["servers"]["local"]["env"]["TOKEN"] == "secret"
    assert "secret" not in str(config.read())
    assert "# keep" in path.read_text()
    before = path.read_bytes()
    with pytest.raises(ValueError, match="already exists"):
        import_mcp(source, config)
    assert path.read_bytes() == before


def test_mcp_secrets_mask_and_roundtrip(tmp_path):
    config = ConfigFile(tmp_path / "config.toml")
    result = config.patch(config.read()["revision"], {"mcp.servers": {
        "demo": {"command": "demo", "env": {"KEY": "private"},
                 "headers": {"Authorization": "Bearer private"}},
    }}, [])
    assert "private" not in str(result)
    assert result["values"]["mcp"]["servers"]["demo"]["env"]["KEY"] == "********"
    config.patch(result["revision"], {"mcp.servers": result["values"]["mcp"]["servers"]}, [])
    assert "Bearer private" in config.path.read_text()


def test_session_auto_archive_threshold_defaults_and_bounds(tmp_path):
    config = ConfigFile(tmp_path / "config.toml")
    state = config.read()
    assert state["values"]["sessions"]["auto_archive_idle_seconds"] == 3600
    assert state["schema"]["sessions.auto_archive_idle_seconds"]["minimum"] == 0
    result = config.patch(state["revision"], {"sessions.auto_archive_idle_seconds": 7200}, [])
    assert result["values"]["sessions"]["auto_archive_idle_seconds"] == 7200
    for bad in (-1, 1.5, True, "3600", 3650 * 86400 + 1):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], {"sessions.auto_archive_idle_seconds": bad}, [])
    assert config.read()["values"]["sessions"]["auto_archive_idle_seconds"] == 7200


def test_cache_warming_setting_defaults_on_and_validates(tmp_path):
    config = ConfigFile(tmp_path / "config.toml")
    state = config.read()
    assert state["values"]["sessions"]["keep_cache_warm"] is True
    result = config.patch(state["revision"], {"sessions.keep_cache_warm": False}, [])
    assert result["values"]["sessions"]["keep_cache_warm"] is False
    for bad in (0, "false", None):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], {"sessions.keep_cache_warm": bad}, [])


def test_shared_ui_preferences_validate_independently(tmp_path):
    config = ConfigFile(tmp_path / "config.toml")
    result = config.patch(config.read()["revision"], {
        "ui.detail": "high", "ui.reduced_motion": True,
    }, [])
    assert result["values"]["ui"] == {"detail": "high", "time_format": "24h", "reduced_motion": True, "favorite_models": [], "onboarded": False}
    config.path.write_text('[ui]\ndetail = "unknown"\nreduced_motion = true\n')
    result = config.read()
    assert result["values"]["ui"] == {"detail": "medium", "time_format": "24h", "reduced_motion": True, "favorite_models": [], "onboarded": False}
    assert "ui.detail: invalid value" in result["errors"]


def test_links_open_in_defaults_to_nexus_and_validates(tmp_path):
    config = ConfigFile(tmp_path / "config.toml")
    state = config.read()
    assert state["values"]["links"]["open_in"] == "nexus"
    assert state["schema"]["links.open_in"]["enum"] == ["nexus", "system"]
    for good in ("system", "nexus"):
        result = config.patch(config.read()["revision"], {"links.open_in": good}, [])
        assert result["values"]["links"]["open_in"] == good
    for bad in ("other", "", True, 0):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], {"links.open_in": bad}, [])
    config.path.write_text('[links]\nopen_in = "other"\n')
    result = config.read()
    assert result["values"]["links"]["open_in"] == "nexus"
    assert "links.open_in: invalid value" in result["errors"]


def test_ui_time_format_defaults_to_24h_and_validates(tmp_path):
    config = ConfigFile(tmp_path / "config.toml")
    state = config.read()
    assert state["values"]["ui"]["time_format"] == "24h"
    assert state["schema"]["ui.time_format"]["enum"] == ["24h", "12h", "system"]
    for good in ("12h", "system", "24h"):
        result = config.patch(config.read()["revision"], {"ui.time_format": good}, [])
        assert result["values"]["ui"]["time_format"] == good
    for bad in ("13h", "", True, 24):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], {"ui.time_format": bad}, [])
    assert config.read()["values"]["ui"]["time_format"] == "24h"
    config.path.write_text('[ui]\ntime_format = "nope"\n')
    result = config.read()
    assert result["values"]["ui"]["time_format"] == "24h"
    assert "ui.time_format: invalid value" in result["errors"]


async def test_provider_list_says_how_to_sign_in(tmp_path: Path, monkeypatch) -> None:
    import httpx

    from nexus.server import build_app, make_runtime
    from nexus.store import Store

    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    monkeypatch.setenv("GROQ_API_KEY", "from-env")
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    runtime = make_runtime(Store(tmp_path / "store.db"))
    app = build_app(runtime, token="token", url="http://test")
    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                                 headers={"authorization": "Bearer token"}) as client:
        providers = {p["id"]: p for p in (await client.get("/api/provider")).json()}
    assert providers["claude"]["note"].startswith("Experimental direct OAuth")
    assert providers["claude"]["methods"] == ["browser", "browser-long", "cli-profile"]
    assert "note" not in providers["codex"]
    assert providers["codex"]["methods"] == ["browser", "device"] and "key_hint" not in providers["codex"]
    assert providers["copilot"]["methods"] == ["device"]
    assert providers["opendesign"]["methods"] == ["api_key", "device"]
    assert providers["opendesign"]["key_env"] == "OPENDESIGN_API_KEY"
    assert providers["opendesign"]["key_hint"].startswith("Cloud Key from https://open-design.ai/cloud/dashboard")
    assert providers["opendesign"]["key_source"] is None and providers["opendesign"]["connected"] is False
    groq = providers["groq"]
    assert (groq["methods"], groq["key_env"], groq["key_source"], groq["connected"]) == (["api_key"], "GROQ_API_KEY", "env", True)
    assert providers["openai"]["key_source"] is None and providers["openai"]["key_hint"].startswith("from ")
    assert all("default_model" not in p for p in providers.values())


def test_favorite_models_validate(tmp_path):
    config = ConfigFile(tmp_path / "config.toml")
    result = config.patch(config.read()["revision"], {"ui.favorite_models": ["claude/sonnet-5"]}, [])
    assert result["values"]["ui"]["favorite_models"] == ["claude/sonnet-5"]
    for bad in ("claude/sonnet-5", ["nope"], ["a/b", "a/b"], [1]):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], {"ui.favorite_models": bad}, [])


def test_tools_disabled_accepts_project_only_names_but_not_malformed_ones(tmp_path: Path) -> None:
    config = ConfigFile(tmp_path / "config.toml")
    ok = ["bash", "my_project_tool", "skill:deploy", "mcp:browser-use"]
    assert config.patch(config.read()["revision"], {"tools.disabled": ok}, [])["values"]["tools"]["disabled"] == ok
    for bad in (["not a name!"], ["-x"], [""], [3], "bash"):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], {"tools.disabled": bad}, [])


@pytest.fixture
def disabled_defaults_app(tmp_path, monkeypatch):
    from nexus.server import build_app, make_runtime
    from nexus.store import Store

    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    (home / "config.toml").write_text('[tools]\ndisabled = ["bash", "only_elsewhere", "skill:nothing"]\n')
    store = Store(tmp_path / "store.db")
    try:
        runtime = make_runtime(remembering(store, "codex/model"))
        yield build_app(runtime, token="token", url="http://test")
    finally:
        store.close()


async def test_a_project_only_disabled_name_does_not_drop_the_other_defaults(tmp_path, disabled_defaults_app) -> None:
    import httpx

    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=disabled_defaults_app), base_url="http://test",
                                 headers={"authorization": "Bearer token"}) as client:
        created = await client.post("/api/session", json={"directory": str(tmp_path)})
        assert created.status_code == 200, created.text
        assert created.json()["disabled_tools"] == ["bash"]


def test_onboarded_flag_defaults_off_and_validates(tmp_path):
    config = ConfigFile(tmp_path / "config.toml")
    assert config.read()["values"]["ui"]["onboarded"] is False
    result = config.patch(config.read()["revision"], {"ui.onboarded": True}, [])
    assert result["values"]["ui"]["onboarded"] is True
    for bad in ("yes", 1, None):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], {"ui.onboarded": bad}, [])
    result = config.patch(config.read()["revision"], {}, ["ui.onboarded"])
    assert result["values"]["ui"]["onboarded"] is False


def test_child_handoff_defaults_and_validation(tmp_path):
    config = ConfigFile(tmp_path / "config.toml")
    values = config.read()["values"]["context"]
    assert values["handoff_percent"] == 80
    assert values["child_handoff_tokens"] == 350000
    assert values["child_handoff_percent"] == 60
    result = config.patch(config.read()["revision"],
                          {"context.child_handoff_tokens": 100, "context.child_handoff_percent": 50}, [])
    assert result["values"]["context"]["child_handoff_tokens"] == 100
    assert result["values"]["context"]["child_handoff_percent"] == 50
    for key, bad in (("context.child_handoff_tokens", -1), ("context.child_handoff_tokens", True),
                     ("context.child_handoff_percent", 101), ("context.child_handoff_percent", 1.5)):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], {key: bad}, [])


def test_config_cache_sees_external_edits_including_equal_size(tmp_path):
    path = tmp_path / "config.toml"
    path.write_text('[defaults]\neffort = "low"\n')
    config = ConfigFile(path)
    assert config.read()["values"]["defaults"]["effort"] == "low"
    before = path.stat()
    path.write_text('[defaults]\neffort = "new"\n')
    after = path.stat()
    assert after.st_size == before.st_size
    assert config.read()["values"]["defaults"]["effort"] == "new"
    # A rewrite that restored the old mtime and kept the size is still seen.
    import os

    restored = path.stat()
    path.write_text('[defaults]\neffort = "old"\n')
    os.utime(path, ns=(restored.st_atime_ns, restored.st_mtime_ns))
    assert (path.stat().st_size, path.stat().st_mtime_ns) == (restored.st_size, restored.st_mtime_ns)
    assert config.read()["values"]["defaults"]["effort"] == "old"
    path.unlink()
    assert config.read()["values"]["defaults"]["effort"] == ""
    path.write_text('[defaults]\neffort = "low"\n')
    assert config.read()["values"]["defaults"]["effort"] == "low"


def test_config_cache_returns_independent_copies(tmp_path):
    path = tmp_path / "config.toml"
    path.write_text('[defaults]\neffort = "low"\n')
    config = ConfigFile(path)
    first = config.read()
    first["values"]["defaults"]["effort"] = "mutated"
    first["values"]["agents"]["models"]["x"] = ["codex/x"]
    first["errors"].append("mutated")
    first["defaults"]["defaults"]["effort"] = "mutated"
    second = config.read()
    assert second["values"]["defaults"]["effort"] == "low"
    assert second["values"]["agents"]["models"] == {}
    assert second["errors"] == []
    assert second["defaults"]["defaults"]["effort"] == ""
    raw, doc, _ = config._read()
    doc["defaults"]["effort"] = "mutated"
    _, fresh_doc, _ = config._read()
    assert fresh_doc["defaults"]["effort"] == "low"
    assert raw == path.read_bytes()


def test_config_write_then_read_returns_new_value(tmp_path):
    path = tmp_path / "config.toml"
    config = ConfigFile(path)
    assert config.read()["values"]["defaults"]["effort"] == ""
    result = config.patch(config.read()["revision"], {"defaults.effort": "high"}, [])
    assert result["values"]["defaults"]["effort"] == "high"
    assert config.read()["values"]["defaults"]["effort"] == "high"
    config.edit_mcp_server("demo", {"command": "demo"}, create=True)
    assert config.read()["values"]["mcp"]["servers"]["demo"]["command"] == "demo"
    assert config.mcp_servers() == {"demo": {"command": "demo"}}


def test_config_repeated_reads_parse_once(tmp_path, monkeypatch):
    import nexus.config as config_mod

    path = tmp_path / "config.toml"
    path.write_text('[defaults]\neffort = "low"\n')
    config = ConfigFile(path)
    assert config.read()["values"]["defaults"]["effort"] == "low"
    calls = 0
    real = config_mod._parse_config

    def counting(raw):
        nonlocal calls
        calls += 1
        return real(raw)

    monkeypatch.setattr(config_mod, "_parse_config", counting)
    for _ in range(20):
        assert config.read()["values"]["defaults"]["effort"] == "low"
    assert calls == 0  # parsed during the warm-up read; every later read is a cache hit
    path.write_text('[defaults]\neffort = "high"\n')
    for _ in range(20):
        assert config.read()["values"]["defaults"]["effort"] == "high"
    assert calls == 1
    assert config.read()["values"]["defaults"]["effort"] == "high"
    assert calls == 1
