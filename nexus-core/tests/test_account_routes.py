import asyncio
import base64
import errno
import json

import httpx
import pytest
from waiting import until

from nexus import cli
from nexus.llmhub import accounts, catalog, hub
from nexus.llmhub.auth import api_key
from nexus.llmhub.auth.claude_direct import ClaudeDirectAuth
from nexus.llmhub.auth.codex import CodexAuth
from nexus.llmhub.auth.store import CredentialStore
from nexus.server import build_app, make_runtime
from nexus.store import Store


def token(user):
    claims = {"https://api.openai.com/auth": {"chatgpt_user_id": user, "chatgpt_account_id": "ws"}}
    jwt = "x." + base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=") + ".x"
    return {"refresh_token": f"refresh-{user}", "access_token": jwt}


@pytest.fixture(autouse=True)
def home(monkeypatch, tmp_path):
    path = tmp_path / "home"
    monkeypatch.setenv("NEXUS10_HOME", str(path))
    for name in ("CLAUDE_CODE_OAUTH_TOKEN", "OPENAI_API_KEY", "GROQ_API_KEY"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setattr(hub, "_SIGN_INS", {})
    return path


@pytest.fixture
def outcomes(monkeypatch):
    """What each fake ChatGPT device sign-in ends with: a user id or an exception."""
    queue: asyncio.Queue = asyncio.Queue()

    async def device_login(self, notify):
        notify("Open https://example.test/device and enter code AB-1")
        outcome = await queue.get()
        if isinstance(outcome, Exception):
            raise outcome
        self._persist(token(outcome))

    monkeypatch.setattr(CodexAuth, "device_login", device_login)
    return queue


@pytest.fixture
async def api(tmp_path):
    runtime = make_runtime(Store(tmp_path / "nexus.db"))
    app = build_app(runtime, token="t", url="http://test")
    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                                 headers={"authorization": "Bearer t"}) as client:
        client.app, client.events = app, []
        publish = runtime.bus.publish

        def record(kind, data, *args, **kwargs):
            client.events.append((kind, dict(data), accounts.get(data.get("provider", ""))))
            return publish(kind, data, *args, **kwargs)

        runtime.bus.publish = record
        yield client


async def rows(api):
    return {r["id"]: r for r in (await api.get("/api/provider")).json()}


async def add(api, base="codex", **body):
    response = await api.post(f"/api/provider/{base}/account", json=body)
    assert response.status_code == 201, response.text
    return response.json()["id"]


async def sign_in(api, provider, outcomes, outcome):
    assert (await api.post(f"/api/provider/{provider}/login", json={"method": "device"})).status_code == 202
    outcomes.put_nowait(outcome)
    state = {}

    async def done():
        state.update((await api.get(f"/api/provider/{provider}/login")).json())
        return state["status"] != "pending"

    for _ in range(500):
        if await done():
            return state
        await asyncio.sleep(0.01)
    raise AssertionError("sign-in did not finish")


async def test_rows_keep_first_accounts_and_list_extras_after_them(api, monkeypatch):
    before = await rows(api)
    assert (before["codex"]["base"], before["codex"]["account"]) == ("codex", 1)
    assert set(before["codex"]) == {"id", "label", "dialect", "base_url", "catalog", "connected", "verified",
                                    "methods", "base", "account", "state"}
    monkeypatch.setenv("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat-env")
    monkeypatch.setenv("OPENAI_API_KEY", "env")
    first = await rows(api)
    claude, openai = await add(api, "claude"), await add(api, "openai")
    after = await rows(api)
    ids = list(after)
    assert ids[ids.index("claude") + 1] == claude and ids[ids.index("openai") + 1] == openai
    assert {k: after[k] for k in first} == first
    assert after[claude]["note"] == "Experimental direct OAuth.\nNexus stores and refreshes its own tokens."
    assert after[claude]["methods"] == ["browser", "browser-long"]
    assert (after[claude]["account"], after[claude]["label"], after[claude]["connected"]) == (2, "Claude 2", False)
    assert (after["claude"]["state"], after[claude]["state"]) == ("active", "pending")
    assert (after[openai]["key_env"], after[openai]["key_source"]) == (None, None)
    assert (after["openai"]["key_env"], after["openai"]["key_source"]) == ("OPENAI_API_KEY", "env")


async def test_account_routes_and_errors(api):
    response = await api.post("/api/provider/codex/account")
    assert response.status_code == 201
    assert (response.json()["label"], response.json()["connected"]) == ("ChatGPT 2", False)
    assert accounts.get("codex-2").state == "pending"
    for target, code in (("codex-2", 400), ("mock", 400), ("claude-code", 400), ("agy", 400), ("nope", 404)):
        assert (await api.post(f"/api/provider/{target}/account")).status_code == code, target
    assert (await api.post("/api/provider/codex/account", json={"label": "chatgpt 2"})).status_code == 400
    renamed = await api.patch("/api/provider/codex-2/account", json={"label": "Work"})
    assert (renamed.status_code, renamed.json()["label"]) == (200, "Work")
    assert (await api.patch("/api/provider/codex-2/account", json={})).status_code == 400
    for target, code in (("codex", 400), ("agy", 400), ("codex-9", 404)):
        assert (await api.patch(f"/api/provider/{target}/account", json={"label": "a"})).status_code == code
        assert (await api.delete(f"/api/provider/{target}/account")).status_code == code
    accounts.activate("codex-2")
    assert (await api.delete("/api/provider/codex-2/account")).status_code == 204
    assert (await api.delete("/api/provider/codex-2/account")).status_code == 404
    assert (await api.patch("/api/provider/codex-2/account", json={"label": "a"})).status_code == 404
    assert (await api.get("/api/provider/codex-2/login")).status_code == 404
    assert "codex-2" not in await rows(api)
    assert [e[1] for e in api.events if e[0] == "provider.account"] == [
        {"provider": "codex-2", "base": "codex", "label": label, "action": action}
        for label, action in (("ChatGPT 2", "added"), ("Work", "renamed"), ("Work", "removed"))]


async def test_failed_then_retried_sign_in_activates_before_connected(api, outcomes):
    extra = await add(api)
    state = await sign_in(api, extra, outcomes, OSError("no"))
    assert state["status"] == "failed" and accounts.get(extra).state == "pending"
    assert (await sign_in(api, extra, outcomes, "u"))["status"] == "connected"
    connected = [e for e in api.events if e[0] == "provider.login" and e[1]["status"] == "connected"]
    assert connected[0][2].state == "active"
    row = (await rows(api))[extra]
    assert (row["connected"], row["state"]) == (True, "active")


async def test_cancelled_sign_in(api, outcomes):
    extra = await add(api)
    assert (await api.post(f"/api/provider/{extra}/login")).status_code == 202
    assert (await api.delete(f"/api/provider/{extra}/login")).status_code == 204
    assert accounts.get(extra) is None
    assert api.events[-1][1]["action"] == "removed"


@pytest.mark.parametrize("target", ["codex", "codex-2"])
async def test_no_cached_token_after_disconnect(api, outcomes, target):
    if target != "codex":
        await add(api)
    stale = hub.sign_in(target)
    stale._access = "old"
    assert (await sign_in(api, target, outcomes, "u"))["status"] == "connected"
    fresh = hub.sign_in(target)
    assert fresh is not stale
    fresh._access = "old"
    assert (await api.delete(f"/api/provider/{target}/login")).status_code == 204
    assert hub.sign_in(target) is not fresh and hub.sign_in(target)._access is None
    assert CredentialStore().read(target) is None
    assert target == "codex" or accounts.get(target).state == "active"


async def test_no_cached_token_after_removal(api, outcomes):
    extra = await add(api)
    await sign_in(api, extra, outcomes, "u")
    cached = hub.sign_in(extra)
    assert (await api.delete(f"/api/provider/{extra}/account")).status_code == 204
    assert hub.sign_in(extra) is not cached and CredentialStore().read(extra) is None


@pytest.mark.parametrize("by_route", [True, False])
async def test_account_removed_during_sign_in_stays_removed(api, outcomes, by_route):
    extra = await add(api)
    accounts.activate(extra)
    assert (await api.post(f"/api/provider/{extra}/login")).status_code == 202
    if by_route:
        assert (await api.delete(f"/api/provider/{extra}/account")).status_code == 204
        outcomes.put_nowait("u")
        await asyncio.sleep(0.05)
    else:
        accounts.remove(extra)  # as the CLI would
        outcomes.put_nowait("u")
        await until(lambda: any(e[1].get("status") == "failed" for e in api.events), "the sign-in to fail")
    assert accounts.get(extra).state == "removed"
    assert CredentialStore().read(extra) is None
    assert not any(e[1].get("status") == "connected" for e in api.events)


async def test_failed_activation_keeps_no_credentials(api, outcomes, monkeypatch):
    extra = await add(api)

    def broken(_):
        raise OSError("disk")

    monkeypatch.setattr(accounts, "activate", broken)
    assert (await sign_in(api, extra, outcomes, "u"))["status"] == "failed"
    assert CredentialStore().read(extra) is None


async def test_duplicate_sign_in_fails_naming_the_account(api, outcomes):
    await sign_in(api, "codex", outcomes, "u")
    extra = await add(api)
    state = await sign_in(api, extra, outcomes, "u")
    assert (state["status"], state["message"]) == ("failed", "codex: already signed in as ChatGPT")
    assert CredentialStore().read(extra) is None


@pytest.mark.parametrize(("base", "port"), [("claude", 54545), ("codex", 1455)])
async def test_busy_callback_port(api, monkeypatch, base, port):
    async def busy(*_, **__):
        raise OSError(errno.EADDRINUSE, "in use")

    monkeypatch.setattr(ClaudeDirectAuth if base == "claude" else CodexAuth, "login", busy)
    extra = await add(api, base)
    await api.post(f"/api/provider/{extra}/login", json={"method": "browser"})
    await until(lambda: any(e[1].get("status") == "failed" for e in api.events), "the sign-in to fail")
    assert f"Port {port} is in use" in (await api.get(f"/api/provider/{extra}/login")).json()["message"]


@pytest.mark.blocks_loop("lifespan startup")
async def test_restart_drops_pending_accounts(api):
    pending = accounts.create("openai").id
    CredentialStore().write(pending, {"api_key": "k"})
    kept = accounts.activate(accounts.create("openai").id).id
    async with api.app.router.lifespan_context(api.app):
        assert accounts.get(pending) is None and CredentialStore().read(pending) is None
        assert accounts.get(kept)


@pytest.mark.blocks_loop("lifespan startup")
async def test_corrupt_registry_does_not_stop_core(api, home, caplog):
    (home / "accounts.json").write_text("secret-looking{")
    (home / "accounts.json").chmod(0o600)
    async with api.app.router.lifespan_context(api.app):
        assert "codex" in await rows(api)
    assert "could not drop unfinished accounts" in caplog.text and "secret-looking" not in caplog.text


async def test_models_carry_the_account_label(api, monkeypatch):
    data = {"openai": {"models": {"gpt-5.4": {"tool_call": True, "reasoning": True}}}}

    async def load(**_):
        return data, "test"

    monkeypatch.setattr(catalog, "load", load)
    extra = accounts.activate(accounts.create("codex", "Work").id).id
    for name in ("codex", extra):
        CredentialStore().write(name, {"refresh_token": "r"})
    models = (await api.get("/api/model", params={"provider": extra})).json()["models"]
    assert [(m["ref"], m["provider_label"], m["provider_base"]) for m in models] == [(f"{extra}/gpt-5.4", "Work", "codex")]
    first = (await api.get("/api/model", params={"provider": "codex"})).json()["models"]
    assert (first[0]["provider_label"], first[0]["provider_base"]) == ("ChatGPT (Codex)", "codex")


def test_cli_login_new(monkeypatch, capsys):
    monkeypatch.setattr(api_key.getpass, "getpass", lambda _: "key")
    assert cli.main(["login", "openai", "--new", "--label", "Work"]) == 0
    assert (accounts.get("openai-2").state, accounts.get("openai-2").label) == ("active", "Work")
    assert "Logged in to openai-2 (Work)." in capsys.readouterr().out
    assert cli.main(["status"]) == 0
    lines = capsys.readouterr().out.splitlines()
    at = next(i for i, line in enumerate(lines) if line.startswith("openai "))
    assert lines[at + 1].startswith("openai-2") and "Work" in lines[at + 1]
    assert cli.main(["logout", "openai-2"]) == 0
    assert "Logged out of openai-2 (Work)." in capsys.readouterr().out
    assert CredentialStore().read("openai-2") is None
    assert cli.main(["login", "openai-2", "--new"]) == 1


@pytest.mark.parametrize(("outcome", "code"), [("", 1), (KeyboardInterrupt(), 130)])
def test_cli_login_new_drops_the_account_on_failure_or_interrupt(monkeypatch, outcome, code):
    def getpass(_):
        if isinstance(outcome, BaseException):
            raise outcome
        return outcome

    monkeypatch.setattr(api_key.getpass, "getpass", getpass)
    assert cli.main(["login", "openai", "--new"]) == code
    assert accounts.list_accounts() == []


def test_cli_login_activates_a_pending_account_and_models_show_it(monkeypatch, capsys):
    async def load(**_):
        return {}, "test"

    monkeypatch.setattr(catalog, "load", load)
    monkeypatch.setattr(api_key.getpass, "getpass", lambda _: "key")
    accounts.create("groq")
    assert cli.main(["login", "groq-2"]) == 0
    assert accounts.get("groq-2").state == "active"
    assert cli.main(["models", "groq-2"]) == 0
    assert "Groq 2 · connected" in capsys.readouterr().out
