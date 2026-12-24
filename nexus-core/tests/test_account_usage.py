"""Usage, Manager consent and doctor per account (plan 25/23.3)."""
import asyncio
import base64
import json
import sys
import time

import httpx
import pytest

from nexus import doctor, provider_usage
from nexus.llmhub import accounts, hub
from nexus.llmhub.auth import SIGN_INS
from nexus.llmhub.auth import codex as codex_auth
from nexus.llmhub.auth.claude_direct_store import DirectStore
from nexus.llmhub.auth.store import CredentialStore
from nexus.llmhub.providers import PROVIDERS
from nexus.manager.consent import Consent
from nexus.store import Store

API_ENV = ("CLAUDE_CODE_OAUTH_TOKEN", "OPENAI_API_KEY", "GROQ_API_KEY", "NVIDIA_API_KEY",
           "OPENCODE_API_KEY", "OPENDESIGN_API_KEY")


@pytest.fixture(autouse=True)
def home(monkeypatch, tmp_path):
    path = tmp_path / "home"
    monkeypatch.setenv("NEXUS10_HOME", str(path))
    monkeypatch.setenv("HOME", str(tmp_path / "user"))
    for name in API_ENV:
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setattr(hub, "_SIGN_INS", {})
    provider_usage._claude_cache.clear()
    provider_usage._claude_blocked.clear()

    async def token(data):
        name = data["refresh_token"].removeprefix("refresh-")
        claims = {"https://api.openai.com/auth": {"chatgpt_account_id": name}}
        body = base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=")
        return {"access_token": f"x.{body}.{name}", "expires_in": 3600}

    monkeypatch.setattr(codex_auth, "_token", token)
    return path


def account(base):
    return accounts.activate(accounts.create(base).id).id


def claude(entry, name):
    DirectStore().write(entry, {"access_token": f"sk-ant-oat-{name}", "refresh_token": f"refresh-{name}",
                                "expires_at": time.time() + 3600})


def codex(entry, name):
    CredentialStore().write(entry, {"refresh_token": f"refresh-{name}"})


def four_accounts():
    second_claude, second_codex = account("claude"), account("codex")
    claude("claude-direct", "11")
    claude(second_claude, "22")
    codex("codex", "33")
    codex(second_codex, "44")
    return second_claude, second_codex


def handler(failing=()):
    def handle(request):
        number = request.headers["authorization"][-2:]
        if number in failing:
            return httpx.Response(500)
        if request.url.host == "api.anthropic.com":
            return httpx.Response(200, json={"five_hour": {"utilization": int(number)}})
        if request.url.path == "/backend-api/wham/usage":
            assert request.headers["chatgpt-account-id"] == number
            return httpx.Response(200, json={"rate_limit": {"primary_window": {
                "used_percent": int(number), "limit_window_seconds": 18000}}})
        return httpx.Response(404)
    return handle


async def usage(handle):
    async with httpx.AsyncClient(transport=httpx.MockTransport(handle)) as client:
        result = await provider_usage.providers_usage(client)
    return {row["id"]: row for row in result["providers"]}


def used(rows):
    return {pid: row["windows"][0]["used_percent"] if row["windows"] else None for pid, row in rows.items()}


async def test_each_account_sends_its_own_token_and_shows_its_own_windows():
    four_accounts()
    rows = await usage(handler())
    assert list(rows) == ["codex", "codex-2", "claude", "claude-2"]
    assert used(rows) == {"codex": 33, "codex-2": 44, "claude": 11, "claude-2": 22}
    second = rows["claude-2"]
    assert (second["base"], second["label"]) == ("claude", "Claude 2")
    assert second["source"] == provider_usage.SOURCES["claude"]
    assert second["dashboard_url"] == provider_usage.DASHBOARD_URLS["claude"]
    assert rows["codex-2"]["label"] == "ChatGPT 2"


@pytest.mark.parametrize("state", ["valid", "none", "cli-profile", "rejected"])
async def test_extra_accounts_never_use_environment_or_cli(monkeypatch, tmp_path, state):
    second = account("claude")
    others = [account(base) for base in ("openai", "opencode", "opendesign", "copilot", "grok")]
    for name in API_ENV:
        monkeypatch.setenv(name, "sk-ant-oat-env")
    profile = tmp_path / "user" / ".claude"
    profile.mkdir(parents=True)
    (profile / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {"accessToken": "sk-ant-oat-cli"}}))
    marker = tmp_path / "started"
    cli = tmp_path / "claude"
    cli.write_text(f"#!{sys.executable}\nopen({str(marker)!r}, 'w').close()\n")
    cli.chmod(0o700)
    monkeypatch.setattr(provider_usage, "cli_path", lambda: str(cli))
    monkeypatch.setattr(provider_usage, "oauth_credentials", lambda *a: pytest.fail("read the CLI credential"))
    monkeypatch.setattr(provider_usage, "interactive_usage", lambda *a: pytest.fail("ran the CLI /usage"))
    monkeypatch.setattr(asyncio, "create_subprocess_exec", lambda *a, **k: pytest.fail("started a process"))
    if state in ("valid", "rejected"):
        claude(second, "22")
    elif state == "cli-profile":
        DirectStore().write(second, {"source": "cli-profile", "profile": {}})
    seen = []

    def handle(request):
        seen.append(request.headers.get("authorization", ""))
        if state == "rejected":
            return httpx.Response(401)
        return httpx.Response(200, json={"five_hour": {"utilization": 22}})

    async with httpx.AsyncClient(transport=httpx.MockTransport(handle)) as client:
        rows = {pid: await provider_usage._row(pid, client) for pid in (second, *others)}
    assert not marker.exists()
    assert not any("env" in value or "cli" in value for value in seen)
    if state == "valid":
        assert used({second: rows[second]}) == {second: 22}
        assert seen == ["Bearer sk-ant-oat-22"]
    else:
        assert rows[second]["error"] and not rows[second]["windows"]
    assert set(provider_usage.connected_providers()) & set(others) == set()


async def test_one_failing_account_leaves_the_others(monkeypatch):
    four_accounts()
    rows = await usage(handler(failing=("22", "33")))
    assert used(rows) == {"codex": None, "codex-2": 44, "claude": 11, "claude-2": None}
    assert rows["claude-2"]["error"] == rows["codex"]["error"] == "HTTP 500 from the usage endpoint"
    assert rows["claude"]["error"] is None and rows["codex-2"]["error"] is None


async def test_a_rate_limited_account_keeps_only_its_own_last_good_numbers():
    four_accounts()
    await usage(handler())

    def limited(request):
        if request.headers["authorization"].endswith("22"):
            return httpx.Response(429)
        return handler()(request)

    rows = await usage(limited)
    assert rows["claude-2"]["stale"] is True
    assert used(rows)["claude-2"] == 22
    assert "stale" not in rows["claude"]
    assert all(key.startswith(("claude:", "claude-2:")) for key in provider_usage._claude_cache)


async def test_rename_disconnect_and_removal_show_in_the_cached_snapshot(tmp_path, monkeypatch):
    second_claude, second_codex = four_accounts()
    rows = await usage(handler())

    async def fetch():
        return {"fetched": 1, "providers": list(rows.values())}

    monkeypatch.setattr(provider_usage, "providers_usage", fetch)
    store = Store(tmp_path / "usage.db")
    try:
        cache = provider_usage.UsageCache(store, lambda: 10)
        await cache.refresh()
        monkeypatch.setattr(httpx.AsyncClient, "send", lambda *a, **k: pytest.fail("made a request"))

        def labels():
            return {row["id"]: row["label"] for row in cache.snapshot()["providers"]}

        accounts.rename(second_claude, "Work")
        assert labels()[second_claude] == "Work"
        SIGN_INS["codex"](instance=second_codex).logout()
        assert list(labels()) == ["codex", "claude", second_claude]
        accounts.remove(second_claude)
        assert list(labels()) == ["codex", "claude"]
        DirectStore().write("claude-direct", None)
        assert list(labels()) == ["codex"]
        restored = provider_usage.UsageCache(store, lambda: 10)
        assert [row["id"] for row in restored.snapshot()["providers"]] == ["codex"]
    finally:
        store.close()


async def test_without_a_registry_rows_only_gain_base(home):
    home.mkdir(mode=0o700)
    claude("claude-direct", "11")
    codex("codex", "33")
    rows = await usage(handler())
    assert not (home / "accounts.json").exists()
    assert list(rows) == ["codex", "claude"]
    assert set(rows["claude"]) == {"id", "base", "label", "source", "plan", "windows", "notes", "error",
                                   "dashboard_url", "reset_credits"}
    assert all(row["base"] == pid and row["label"] == provider_usage.LABELS[pid] for pid, row in rows.items())


async def test_a_corrupt_registry_keeps_first_accounts(home):
    codex("codex", "33")
    (home / "accounts.json").write_text("{")
    (home / "accounts.json").chmod(0o600)
    assert list(await usage(handler())) == ["codex"]


@pytest.mark.parametrize("base", ["claude", "codex"])
def test_consent_is_per_account_with_the_base_policy(tmp_path, base):
    second = account(base)
    store = Store(tmp_path / "consent.db")
    try:
        consent = Consent(store)
        first = consent.set(f"{base}/model", True)
        status = consent.status(f"{second}/model")
        assert status["required"] is True and status["provider"] == second
        assert f"{accounts.get(second).label} ({PROVIDERS[base].label})" in status["notice"]
        assert ("goes to OpenAI" in status["notice"]) == (base == "codex")
        consent.set(f"{second}/model", True)
        consent.set(f"{second}/model", False)
        assert consent.status(f"{base}/model")["accepted_at"] == first["accepted_at"]
        consent.set(f"{base}/model", False)
        consent.set(f"{second}/model", True)
        assert consent.status(f"{base}/model")["required"] is True
    finally:
        store.close()


def corrupt(home):
    (home / "accounts.json").write_text("{")
    (home / "accounts.json").chmod(0o600)


@pytest.fixture
def consent(tmp_path):
    store = Store(tmp_path / "consent.db")
    yield Consent(store)
    store.close()


def test_a_renamed_account_notice_still_names_its_provider(home, consent):
    second = account("claude")
    accounts.rename(second, "Work")
    assert f"sent to Work ({PROVIDERS['claude'].label}), which" in consent.status(f"{second}/m")["notice"]
    corrupt(home)
    assert f"({PROVIDERS['claude'].label})" in consent.status(f"{second}/m")["notice"]


@pytest.mark.parametrize("state", ["pending", "removed", "unknown", "corrupt"])
def test_consent_needs_an_active_account_and_can_always_be_withdrawn(home, consent, state):
    second = accounts.create("claude").id
    if state in ("removed", "corrupt"):
        accounts.activate(second)
        consent.set(f"{second}/m", True)
    if state == "removed":
        accounts.remove(second)
    elif state == "unknown":
        second = "claude-9"
    elif state == "corrupt":
        corrupt(home)
    status = consent.status(f"{second}/m")
    assert status["required"] is True and status["accepted_at"] is None
    with pytest.raises(ValueError, match="not an active account"):
        consent.set(f"{second}/m", True)
    assert consent.set(f"{second}/m", False)["accepted_at"] is None
    assert consent.store.preference(f"manager.consent.{second}") is None


def test_a_reused_pending_id_still_needs_consent(consent):
    first = accounts.create("claude").id
    with pytest.raises(ValueError):
        consent.set(f"{first}/m", True)
    accounts.drop_pending(first)
    assert account("claude") == first
    assert consent.status(f"{first}/m")["required"] is True


@pytest.mark.parametrize("provider", ["codex", "openai", "claude"])
def test_first_account_notice_is_unchanged(consent, provider):
    notice = consent.set(f"{provider}/m", True)["notice"]
    assert f"is sent to {PROVIDERS[provider].label}, which runs it." in notice
    assert notice.endswith("this goes to OpenAI.") == (provider != "claude")
    assert consent.status(f"{provider}/m")["required"] is False


def test_doctor_names_extra_accounts_by_label():
    second = account("claude")
    claude("claude-direct", "11")
    claude(second, "22")
    accounts.rename(second, "Work")
    assert doctor.check_sign_ins() == {"name": "sign-ins", "status": "ok", "detail": "claude, Work"}


def test_doctor_reports_a_corrupt_registry(home):
    codex("codex", "33")
    (home / "accounts.json").write_text("{")
    (home / "accounts.json").chmod(0o600)
    row = doctor.check_sign_ins()
    assert row["status"] == "fail" and "accounts.json" in row["detail"]
