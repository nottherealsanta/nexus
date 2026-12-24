import asyncio
import base64
import json
import os
import time

import httpx
import pytest
from waiting import until

from nexus import runtime as runtime_module
from nexus.llmhub import accounts, catalog, hub
from nexus.llmhub.auth import SIGN_INS, sign_in_for
from nexus.llmhub.auth import codex as codex_auth
from nexus.llmhub.auth.claude_direct import ClaudeDirectAuth
from nexus.llmhub.auth.claude_direct_store import DirectStore
from nexus.llmhub.auth.errors import AuthError
from nexus.llmhub.auth.store import CredentialStore
from nexus.llmhub.providers import make
from nexus.llmhub.types import Message, Reasoning, Request, Text
from nexus.server import make_runtime
from nexus.store import Store

API_ENV = {"openai": "OPENAI_API_KEY", "groq": "GROQ_API_KEY", "nvidia": "NVIDIA_API_KEY",
           "opencode": "OPENCODE_API_KEY", "opendesign": "OPENDESIGN_API_KEY"}


@pytest.fixture(autouse=True)
def home(monkeypatch, tmp_path):
    path = tmp_path / "home"
    monkeypatch.setenv("NEXUS10_HOME", str(path))
    for name in ("CLAUDE_CODE_OAUTH_TOKEN", *API_ENV.values()):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setattr(hub, "_SIGN_INS", {})
    return path


def account(base):
    return accounts.activate(accounts.create(base).id).id


def claude_entry(name, expires=3600):
    return {"access_token": f"sk-ant-oat-{name}", "refresh_token": f"refresh-{name}", "expires_at": time.time() + expires}


def jwt(user, workspace="ws"):
    claims = {"https://api.openai.com/auth": {"chatgpt_user_id": user, "chatgpt_account_id": workspace}}
    return "x." + base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=") + ".x"


def codex_token(user, name="t"):
    return {"refresh_token": f"refresh-{name}", "access_token": jwt(user)}


def test_without_registry_nothing_changes(home):
    CredentialStore().write("codex", {"refresh_token": "r"})
    before = (home / "auth.json").read_bytes()
    assert hub.connected() == ["codex"]
    assert hub.split_ref("m") == ("codex", "m")
    assert hub.split_ref("claude-direct/m") == ("claude", "m")
    assert hub.provider_for("codex/m")[0].name == "codex"
    with pytest.raises(ValueError, match="unknown provider"):
        hub.split_ref("claude-2/m")
    assert (home / "auth.json").read_bytes() == before
    assert not (home / "accounts.json").exists()


@pytest.mark.asyncio
async def test_claude_accounts_send_and_refresh_their_own_tokens():
    second = account("claude")
    store = DirectStore()
    store.write("claude-direct", claude_entry("one", expires=0))
    store.write(second, claude_entry("two", expires=0))
    sent = []

    def handle(request):
        sent.append(json.loads(request.content)["refresh_token"])
        return httpx.Response(200, json={"access_token": f"sk-ant-oat-new-{sent[-1]}", "expires_in": 3600})

    async with httpx.AsyncClient(transport=httpx.MockTransport(handle)) as client:
        first = ClaudeDirectAuth(client=client)
        extra = ClaudeDirectAuth(client=client, instance=second)
        assert (await extra.headers())["authorization"] == "Bearer sk-ant-oat-new-refresh-two"
        assert store.read("claude-direct")["access_token"] == "sk-ant-oat-one"
        assert (await first.headers())["authorization"] == "Bearer sk-ant-oat-new-refresh-one"
    assert sent == ["refresh-two", "refresh-one"]
    assert hub.connected() == ["claude", second]


@pytest.mark.asyncio
async def test_codex_accounts_send_and_refresh_their_own_tokens(monkeypatch):
    second = account("codex")
    store = CredentialStore()
    store.write("codex", {"refresh_token": "one", "account_id": "a"})
    store.write(second, {"refresh_token": "two", "account_id": "b"})

    async def token(data):
        return {"access_token": f"access-{data['refresh_token']}", "refresh_token": data["refresh_token"] + "+"}

    monkeypatch.setattr(codex_auth, "_token", token)
    assert (await hub.sign_in(second).headers())["authorization"] == "Bearer access-two"
    assert store.read("codex")["refresh_token"] == "one"
    assert (await hub.sign_in("codex").headers())["authorization"] == "Bearer access-one"
    assert store.read(second)["refresh_token"] == "two+"
    assert store.read("codex")["refresh_token"] == "one+"


@pytest.mark.asyncio
async def test_extra_accounts_ignore_environment_credentials(monkeypatch):
    extras = {base: account(base) for base in ("claude", *API_ENV)}
    monkeypatch.setenv("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat-env")
    for name in API_ENV.values():
        monkeypatch.setenv(name, "env-key")
    for base, extra in extras.items():
        auth = sign_in_for(extra)
        assert not auth.logged_in()
        with pytest.raises(AuthError):
            await auth.headers()
        auth.logout()
        if base != "claude":
            assert auth.key_source() is None
            first = SIGN_INS[base]()
            assert first.key_source() == "env"
            assert (await first.headers())["authorization"] == "Bearer env-key"
    claude = sign_in_for(extras["claude"])
    assert claude.methods == ("browser", "browser-long")
    for method in ("cli", "cli-profile"):
        with pytest.raises(AuthError, match="unsupported"):
            await claude.login(method)
    DirectStore().write(extras["claude"], claude_entry("two"))
    assert (await claude.headers())["authorization"] == "Bearer sk-ant-oat-two"
    claude.logout()
    assert DirectStore().read(extras["claude"]) is None
    assert (await SIGN_INS["claude"]().headers())["authorization"] == "Bearer sk-ant-oat-env"
    with pytest.raises(AuthError, match="unset"):
        SIGN_INS["claude"]().logout()


def test_duplicate_codex_sign_in_is_refused():
    CredentialStore().write("codex", {"refresh_token": "old", "account_id": "ws"})
    second, third = account("codex"), account("codex")
    sign_in_for(second)._persist(codex_token("u"))  # the first has no user id: allowed
    assert CredentialStore().read(second)["user_id"] == "u"
    sign_in_for(second)._persist(codex_token("u"))
    for target in (third, "codex"):
        before = CredentialStore().read(target)
        with pytest.raises(AuthError, match="already signed in as ChatGPT 2"):
            sign_in_for(target)._persist(codex_token("u", "new"))
        assert CredentialStore().read(target) == before
    sign_in_for(third)._persist(codex_token("other-member"))


@pytest.mark.asyncio
async def test_duplicate_claude_sign_in_is_refused():
    second = account("claude")
    identity = {"account": {"uuid": "u"}, "organization": {"uuid": "o"}}
    DirectStore().write("claude-direct", {**claude_entry("one"), **identity})

    def handle(request):
        return httpx.Response(200, json={"access_token": "sk-ant-oat-x", "refresh_token": "r", "expires_in": 3600, **identity})

    async def sign_in(target):
        async with httpx.AsyncClient(transport=httpx.MockTransport(handle)) as client:
            auth = ClaudeDirectAuth(client=client, callback_port=0, instance=target)
            tasks = []

            def browser(url):
                query = httpx.URL(url).params
                callback = f"{query['redirect_uri']}?code=c&state={query['state']}".replace("localhost", "127.0.0.1")

                async def visit():
                    async with httpx.AsyncClient(trust_env=False) as visitor:
                        await visitor.get(callback)

                tasks.append(asyncio.ensure_future(visit()))
                return True

            await auth.login(browser_open=browser)

    with pytest.raises(AuthError, match="already signed in as Claude"):
        await sign_in(second)
    assert DirectStore().read(second) is None
    await sign_in("claude")


def test_ids_labels_and_states():
    first = accounts.create("claude")
    assert (first.id, first.label, first.state) == ("claude-2", "Claude 2", "pending")
    assert accounts.drop_pending(first.id)
    assert accounts.create("claude").id == "claude-2"
    accounts.activate("claude-2")
    accounts.remove("claude-2")
    assert accounts.create("claude").id == "claude-3"
    assert accounts.purge_pending() == ["claude-3"]
    assert [a.id for a in accounts.list_accounts()] == ["claude-2"]
    assert account("codex") == "codex-2"
    assert accounts.label_of("codex-2") == "ChatGPT 2"
    assert accounts.base_of("codex-2") == "codex"
    assert (accounts.base_of("agy"), accounts.label_of("codex")) == ("agy", "ChatGPT (Codex)")
    assert accounts.label_of("claude-code")
    assert accounts.rename("codex-2", "  Work  ").label == "Work"
    other = account("codex")
    for bad in ("", "  ", "x" * 41, "a\nb", "work", "CLAUDE", "chatgpt (codex)"):
        with pytest.raises(ValueError):
            accounts.rename(other, bad)
    for base in ("mock", "claude-code", "agy"):
        with pytest.raises(ValueError):
            accounts.create(base)


def test_sign_in_cannot_store_for_a_dropped_account():
    pending = accounts.create("openai").id
    auth = sign_in_for(pending)
    accounts.drop_pending(pending)
    with pytest.raises(AuthError, match="removed"):
        auth.set_key("key")
    assert CredentialStore().read(pending) is None


@pytest.mark.parametrize("content", ["{", "[]", '{"claude-2": {}}'])
def test_corrupt_registry(home, content):
    account("claude")
    path = home / "accounts.json"
    path.write_text(content)
    with pytest.raises(accounts.AccountsError):
        hub.split_ref("claude-2/m")
    with pytest.raises(accounts.AccountsError):
        accounts.create("claude")
    assert path.read_text() == content


def test_badly_permissioned_registry(home):
    account("claude")
    path = home / "accounts.json"
    assert path.stat().st_mode & 0o777 == 0o600
    assert accounts.get("claude-2")
    os.chmod(path, 0o644)
    with pytest.raises(accounts.AccountsError, match="private"):
        accounts.get("claude-2")


def test_removed_account_parses_and_fails_clearly():
    second = account("claude")
    DirectStore().write(second, claude_entry("two"))
    cached = hub.sign_in(second)
    accounts.remove(second)
    assert DirectStore().read(second) is None
    assert hub.sign_in(second) is not cached
    assert hub.split_ref("claude-2/m") == ("claude-2", "m")
    assert "claude-2" not in hub.connected()
    with pytest.raises(ValueError, match="Claude 2 was removed; choose another model"):
        hub.provider_for("claude-2/m")


def test_sign_out_forgets_the_cached_sign_in():
    second = account("openai")
    cached = hub.sign_in(second)
    cached.set_key("key")
    hub.sign_out(second)
    assert hub.sign_in(second) is not cached
    assert accounts.get(second).state == "active"


@pytest.mark.parametrize("base", ["claude", "codex", "grok", "groq"])
def test_reasoning_stays_with_its_account(base):
    second = account(base)
    raw = {"claude": {"type": "thinking", "thinking": "t", "signature": "SIGNED"},
           "codex": {"type": "reasoning", "encrypted_content": "SIGNED"},
           "grok": {"type": "reasoning", "encrypted_content": "SIGNED"},
           "groq": {"field": "reasoning_content", "reasoning_content": "SIGNED"}}[base]
    model = {"claude": "claude-sonnet-4-5", "codex": "gpt-5.4", "grok": "grok-4", "groq": "m"}[base]
    for origin, target in ((base, second), (second, base), (base, base), (second, second)):
        provider, _ = hub.provider_for(f"{target}/{model}")
        assert provider.name == target
        messages = (Message("user", (Text("hi"),)), Message("assistant", (Reasoning("t", origin, raw), Text("a", origin))),
                    Message("user", (Text("again"),)))
        body = provider.body(Request(model=model, instructions="i", messages=messages))
        replayed = ("reasoning_content" if base == "groq" else "SIGNED") in json.dumps(body)
        if base == "grok":  # this provider does not replay encrypted reasoning at all
            assert not replayed or origin == target
        else:
            assert replayed == (origin == target)


@pytest.mark.asyncio
async def test_catalog_refs_carry_the_account():
    data = {"anthropic": {"models": {"claude-sonnet-4-5": {"tool_call": True, "cost": {"input": 3, "output": 15}}}},
            "openai": {"models": {"gpt-5.4": {"tool_call": True, "reasoning": True}, "o3": {"tool_call": True}}}}
    for base in ("claude", "codex"):
        second = account(base)
        first, extra = catalog.models_for(data, base), await catalog.list_models(data, second)
        assert [m.ref for m in extra] == [f"{second}/{m.id}" for m in first]
        assert [(m.input_cost, m.output_cost, m.efforts) for m in extra] == [
            (m.input_cost, m.output_cost, m.efforts) for m in first]


@pytest.mark.asyncio
async def test_opendesign_lists_with_the_accounts_own_key(monkeypatch):
    second = account("opendesign")
    sign_in_for(second).set_key("second-key")
    used = []

    async def discover(key, **_):
        used.append(key)
        return [catalog.ModelInfo("opendesign", "m", "m", None, None, False, (), None, None, None, None)]

    monkeypatch.setattr(catalog, "discover_opendesign", discover)
    assert [m.ref for m in await catalog.list_models({}, second)] == [f"{second}/m"]
    assert used == ["second-key"]


async def test_a_removed_account_fails_the_turn_cleanly(tmp_path):
    project_dir = tmp_path / "proj"
    project_dir.mkdir()
    second = account("claude")
    rt = make_runtime(Store(tmp_path / "nexus.db"))
    project = rt.open_project(str(project_dir))
    session = rt.create_session(project, title=None, model=f"{second}/claude-sonnet-4-5", permission=None)
    assert runtime_module._claude_ref(session.model)
    assert "Claude Code" in rt.starting_for(session)["system_prompt"]
    accounts.remove(second)
    turn_id = rt.prompt(session.id, "go")["turn_id"]
    await until(lambda: not rt.turns, "the turn to fail")
    assert turn_id
    assert rt.errors[session.id] == "Claude 2 was removed; choose another model"


def test_copilot_account_keeps_base_quirks():
    second = account("copilot")
    provider, _ = hub.provider_for(f"{second}/gpt-5.4")
    assert type(provider) is type(make("copilot", None, "gpt-5.4"))
    assert provider.name == second
