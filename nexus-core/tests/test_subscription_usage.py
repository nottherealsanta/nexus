import json
import sys

import httpx
import pytest

from nexus import claude_usage
from nexus import provider_usage as usage
from nexus.claude_usage import interactive_usage, oauth_credentials


@pytest.fixture(autouse=True)
def _short_quiet_period(monkeypatch):
    # Production waits 2 s of silence before trusting a panel; the fake CLIs here go quiet at once. The startup delay must outlast a loaded
    # machine's interpreter start (the probe gives up on a screen with no prompt once it passes).
    monkeypatch.setattr(claude_usage, "QUIET_PERIOD", 0.2)
    monkeypatch.setattr(claude_usage, "STARTUP_DELAY", 1.0)
    usage._claude_cache.clear()
    usage._claude_blocked.clear()


@pytest.mark.parametrize("plan", ["free", "plus", "pro", "team", "business", "enterprise", "edu", "future"])
@pytest.mark.parametrize("parent", ["root", "rate_limit", "spend_control"])
def test_codex_all_plans_and_limit_locations(plan, parent):
    limit = {"individualLimit": {"limit": "1000", "used": "36.8", "remainingPercent": 96, "reset_at": 1793491200}}
    data = {"plan_type": plan, **(limit if parent == "root" else {parent: limit})}
    result = usage.parse_codex(data)
    assert result["plan"] == plan.title()
    window = result["windows"][0]
    assert window["used_percent"] == 4
    assert window["kind"] == "monthly"
    assert window["resets_at"] == 1793491200


def test_missing_data_is_not_zero_or_unlimited():
    assert usage.parse_codex({})["windows"] == []
    assert usage.parse_codex({"individual_limit": {"limit": 500}})["windows"][0]["used_percent"] is None
    assert usage.parse_claude_oauth({})["notes"]
    assert usage.parse_codex_monthly({"effective_monthly_limit": {"limit": 500, "enforcement_mode": "NONE"}}) is None
    with pytest.raises(usage.UsageError):
        usage.parse_codex_monthly({"effective_monthly_limit": {"limit": "bad"}})
    with pytest.raises(usage.UsageError):
        usage.parse_claude("Context: 99% used")


def test_monthly_limit_survives_many_side_windows():
    side = {"primary_window": {"used_percent": 10}, "secondary_window": {"used_percent": 20}}
    result = usage.parse_codex({"rate_limit": side, "individual_limit": {"limit": 1000, "used": 100},
        "additional_rate_limits": [{"rate_limit": side}] * 8})
    assert len(result["windows"]) == usage.MAX_WINDOWS
    assert any(w["label"] == "Monthly credits" for w in result["windows"])


@pytest.mark.parametrize("plan", ["pro", "max", "team", "enterprise", ""])
def test_claude_spend_only_is_valid_and_minor_units(plan):
    result = usage.parse_claude_oauth({"five_hour": None, "seven_day": None, "extra_usage": {
        "is_enabled": True, "monthly_limit": 2000, "used_credits": 763, "currency": "EUR"}}, plan)
    window = result["windows"][0]
    assert window["label"] == "Spend limit"
    assert window["used_percent"] == 38.15
    assert window["detail"] == "EUR 7.63 of 20.00"
    assert window["resets_at"] is None
    assert window["period_seconds"] is None


def test_claude_weekly_only_and_disabled_extra_usage():
    result = usage.parse_claude_oauth({"seven_day": {"utilization": 10},
        "seven_day_sonnet": {"utilization": 1}, "extra_usage": {"is_enabled": False}})
    assert [w["kind"] for w in result["windows"]] == ["weekly", "other"]
    assert [w["used_percent"] for w in result["windows"]] == [10, 1]


@pytest.mark.parametrize("suffix", ["", " · Resets Dec 1 (Asia/Calcutta)"])
def test_claude_multiline_and_spend_cli(suffix):
    result = usage.parse_claude("Current week (all models)\n████ 10% used\n"
                                "Resets Nov 9 at 9am (UTC)\nCurrent week (Sonnet only)\n1% used\n"
                                "Usage insights\n99% used\nUsage credits\n$42.00 / $1,000.00 spent" + suffix)
    assert [w["used_percent"] for w in result["windows"]] == [10, 1, 4.2]
    assert usage.parse_claude("Usage credits\n$42.00 / $1,000.00 spent")["windows"][0]["kind"] == "monthly"
    with pytest.raises(usage.UsageError):
        usage.parse_claude("Usage insights\n99% used\nsecret startup text")


def test_credentials_are_profile_scoped_and_stale_tokens_are_not_used(tmp_path, monkeypatch):
    monkeypatch.setattr(claude_usage.sys, "platform", "linux")
    default = tmp_path / ".claude"
    default.mkdir()
    path = default / ".credentials.json"
    path.write_text(json.dumps({"claudeAiOauth": {"accessToken": "secret", "subscriptionType": "enterprise"}}))
    env = {"HOME": str(tmp_path)}
    assert oauth_credentials(env) == ("secret", "enterprise")
    assert oauth_credentials({**env, "CLAUDE_CONFIG_DIR": str(tmp_path / "different")}) is None
    assert oauth_credentials({**env, "CLAUDE_CONFIG_DIR": "different", "CLAUDE_SECURESTORAGE_CONFIG_DIR": ""}) == ("secret", "enterprise")
    path.write_text(json.dumps({"claudeAiOauth": {"accessToken": "secret", "expiresAt": 1}}))
    with pytest.raises(claude_usage.ExpiredCredentials):
        oauth_credentials(env)


def test_keychain_first_and_file_fallback(tmp_path, monkeypatch):
    monkeypatch.setattr(claude_usage.sys, "platform", "darwin")
    root = tmp_path / ".claude"
    root.mkdir()
    (root / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {"accessToken": "file"}}))
    class Result:
        returncode = 0
        stdout = b'{"claudeAiOauth":{"accessToken":"keychain"}}'
    result = Result()
    monkeypatch.setattr(claude_usage.subprocess, "run", lambda *a, **k: result)
    assert oauth_credentials({"HOME": str(tmp_path)}) == ("keychain", "")
    result.returncode = 1
    assert oauth_credentials({"HOME": str(tmp_path)}) == ("file", "")
    (root / ".credentials.json").unlink()
    assert oauth_credentials({"HOME": str(tmp_path)}) is None


@pytest.mark.parametrize("status,body,retry", [(400, "", True), (403, "other", True), (403, "user:profile", False)])
async def test_claude_inventory_retry(status, body, retry):
    usage._claude_cache.clear()
    usage._claude_blocked.clear()
    seen = []
    def handler(request):
        seen.append(request)
        if len(seen) == 1:
            return httpx.Response(status, text=body)
        return httpx.Response(200, json={"five_hour": {"utilization": 12}, "cedar_ember": {"eligible": True,
                              "grants": [{"resets_left": 1, "paused": False}]}})
    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        if retry:
            result = await usage._claude_fetch(client, "test-retry", "")
            assert result["windows"][0]["used_percent"] == 12
            assert result["reset_credits"] is None
            assert str(seen[1].url) == usage.CLAUDE_URL
        else:
            with pytest.raises(usage.UsageError, match="403"):
                await usage._claude_fetch(client, "test-retry", "")
    assert len(seen) == (2 if retry else 1)
    assert seen[0].headers["user-agent"].startswith("claude-cli/")


async def test_claude_rate_limit_cached(monkeypatch):
    usage._claude_cache.clear()
    usage._claude_blocked.clear()
    now = [1000.0]
    monkeypatch.setattr(usage.time, "time", lambda: now[0])
    calls = []
    def handler(request):
        calls.append(request)
        return httpx.Response(200, json={"five_hour": {"utilization": 15}}) if len(calls) == 1 else httpx.Response(429, headers={"Retry-After": "120"})
    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        await usage._claude_fetch(client, "rate-test", "")
        result = await usage._claude_fetch(client, "rate-test", "")
        assert result["stale"] and result["windows"][0]["used_percent"] == 15
        await usage._claude_fetch(client, "rate-test", "")
        assert len(calls) == 2
        now[0] += 121
        await usage._claude_fetch(client, "rate-test", "")
        assert len(calls) == 3
    usage._claude_cache.clear()
    usage._claude_blocked.clear()


def test_claude_reset_guards():
    parse = usage.parse_claude_reset_credits
    block = lambda grants: {"eligible": True, "grants": grants}
    grant = lambda n: {"resets_left": n, "paused": False}
    assert parse(block([grant(51)])) is None
    assert parse(block([grant(1)] * 201)) is None
    assert parse(block([grant(30), grant(21)])) is None
    assert parse(block([{"resets_left": 1}, grant(1)]))["available"] == 2


@pytest.mark.parametrize("installed,sent", [("2.1.400", "2.1.400"), (None, usage.CLAUDE_CLI_VERSION)])
async def test_claude_resets_are_requested_as_a_current_cli(monkeypatch, installed, sent):
    usage._claude_cache.clear()
    usage._claude_blocked.clear()
    monkeypatch.setattr(usage, "cli_path", lambda: "/claude")
    monkeypatch.setattr(usage, "cli_version", lambda executable: installed)
    def handler(request):
        # What Claude answers an old version: no grants, reason `cli_version`.
        current = request.headers["user-agent"] == f"claude-cli/{sent} (external, cli)"
        return httpx.Response(200, json={"five_hour": {"utilization": 8}, "cedar_ember": {
            "eligible": current, "ineligible_reason": None if current else "cli_version",
            "grants": [{"resets_total": 1, "resets_left": 1}] if current else []}})
    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        result = await usage._claude_fetch(client, "version-test", "")
    assert result["reset_credits"] == {"available": 1, "expires_at": []}
    usage._claude_cache.clear()


@pytest.mark.parametrize("failure", [False, True])
async def test_codex_optional_monthly_enrichment_preserves_main_data(monkeypatch, failure):
    class Auth:
        async def headers(self):
            return {"authorization": "Bearer secret", "chatgpt-account-id": "workspace"}
    monkeypatch.setitem(usage.SIGN_INS, "codex", Auth)
    seen = []
    def handler(request):
        seen.append(request.url.path)
        if request.url.path.endswith("/usage"):
            return httpx.Response(200, json={"plan_type": "business", "spend_control": {}, "rate_limit": {
                "primary_window": {"used_percent": 20, "limit_window_seconds": 18000}}})
        return httpx.Response(404 if failure else 200, json={"current_month_usage": "100",
            "effective_monthly_limit": {"limit": "1000", "enforcement_mode": "HARD_CAP"}})
    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        result = await usage._codex(client)
    assert any(w["used_percent"] == 20 for w in result["windows"])
    assert len(result["windows"]) == (1 if failure else 2)
    assert len(seen) == 3
    assert "secret" not in json.dumps(result)


async def test_claude_oauth_no_cli_prompt(monkeypatch):
    monkeypatch.setattr(usage, "cli_path", lambda: "claude")
    monkeypatch.setattr(usage, "claude_status", lambda: {"subscriptionType": "enterprise"})
    monkeypatch.setattr(usage, "oauth_credentials", lambda env: ("secret", "enterprise"))
    def handler(request):
        assert request.url == usage.CLAUDE_OAUTH_URL
        assert request.headers["anthropic-beta"] == "oauth-2025-04-20"
        return httpx.Response(200, json={"extra_usage": {"is_enabled": True, "monthly_limit": 10000, "used_credits": 1000}})
    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        result = await usage._claude(client)
    assert result["windows"][0]["used_percent"] == 10
    assert "secret" not in json.dumps(result)


@pytest.mark.parametrize("status", [401, 403, 429])
async def test_claude_auth_fallback_but_not_rate_limit(monkeypatch, status):
    monkeypatch.setattr(usage, "cli_path", lambda: "claude")
    monkeypatch.setattr(usage, "claude_status", lambda: {"subscriptionType": "enterprise"})
    monkeypatch.setattr(usage, "oauth_credentials", lambda env: ("secret", "enterprise"))
    calls = []
    async def fallback(*args):
        calls.append(args)
        return "Usage credits\n$42.00 / $1,000.00 spent"
    monkeypatch.setattr(usage, "interactive_usage", fallback)
    async with httpx.AsyncClient(transport=httpx.MockTransport(lambda request: httpx.Response(status))) as client:
        if status == 429:
            with pytest.raises(usage.UsageError, match="HTTP 429"):
                await usage._claude(client)
            assert not calls
        else:
            result = await usage._claude(client)
            assert result["plan"] == "Enterprise"
            assert len(calls) == 1


async def test_codex_has_no_notes_and_reads_reset_credits(monkeypatch):
    class Auth:
        async def headers(self):
            return {"authorization": "Bearer secret", "chatgpt-account-id": "workspace"}
    monkeypatch.setitem(usage.SIGN_INS, "codex", Auth)
    def handler(request):
        if request.url.path.endswith("/rate-limit-reset-credits"):
            return httpx.Response(200, json={"available_count": 1, "credits": [
                {"status": "available", "expires_at": 4_000_000_000},
                {"status": "redeemed", "expires_at": 4_000_000_001},
                {"status": "available", "expires_at": 1}]})
        if request.url.path.endswith("/usage"):
            return httpx.Response(200, json={"account_id": "workspace", "credits": {"has_credits": True, "unlimited": True}})
        return httpx.Response(403)
    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        result = await usage._codex(client)
    assert result["notes"] == []
    assert result["reset_credits"] == {"available": 1, "expires_at": [4_000_000_000]}


async def test_codex_reset_credit_failure_is_none(monkeypatch):
    class Auth:
        async def headers(self):
            return {"authorization": "Bearer secret"}
    monkeypatch.setitem(usage.SIGN_INS, "codex", Auth)
    handler = lambda r: httpx.Response(200, json={}) if r.url.path.endswith("/usage") else httpx.Response(500)
    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        assert (await usage._codex(client))["reset_credits"] is None


def test_claude_cedar_ember_grants():
    now = 1_000
    grant = lambda **k: {"resets_left": 2, "resets_total": 3, "starts_at": 500, "ends_at": 2_000, "paused": False} | k
    block = {"eligible": True, "grants": [grant(), grant(paused=True), grant(ends_at=900), grant(starts_at=1500),
                                          grant(resets_left=0), grant(ends_at=1_500, resets_left=1)]}
    assert usage.parse_claude_reset_credits(block, now) == {"available": 3, "expires_at": [1_500, 2_000, 2_000]}
    assert usage.parse_claude_reset_credits({**block, "eligible": False}, now) is None
    assert usage.parse_claude_reset_credits(None, now) is None


def test_claude_oauth_skips_breakdown_and_empty_subtypes():
    result = usage.parse_claude_oauth({
        "five_hour": {"utilization": 1}, "seven_day": {"utilization": 2},
        "seven_day_breakdown": {"utilization": 9}, "seven_day_opus": {"utilization": None},
        "seven_day_sonnet": {"utilization": 3}})
    assert [w["label"] for w in result["windows"]] == ["5-hour session", "Weekly", "Weekly (Sonnet)"]
    assert result["reset_credits"] is None


async def test_row_defaults_carry_new_keys():
    async with httpx.AsyncClient(transport=httpx.MockTransport(lambda r: httpx.Response(500))) as client:
        row = await usage._row("opencode", client)
    assert row["dashboard_url"] == "https://opencode.ai/auth" and row["reset_credits"] is None


@pytest.mark.skipif(sys.platform == "win32", reason="PTY requires POSIX")
@pytest.mark.parametrize("caption", ["Show plan", "Show session cost, plan usage, and activity stats"])
async def test_pty_verifies_command_before_enter(tmp_path, caption):
    cli = tmp_path / "claude"
    cli.write_text(f'#!{sys.executable}\n' + '''import os, tty
tty.setraw(0)
os.write(1, "❯\\r\\n".encode())
command = os.read(0, 6)
if command != b"/usage":
    raise SystemExit(1)
os.write(1, "❯ /usage CAPTION".encode())
assert os.read(0, 1) == b"\\r"
os.write(1, b"\\x1b[2J\\x1b[HUsage credits\\r\\n$42.00 / $1,000.00 spent")
import time
time.sleep(20)
'''.replace("CAPTION", caption))
    cli.chmod(0o700)
    text = await interactive_usage(str(cli), {"HOME": str(tmp_path)}, 8)
    assert text is not None
    assert usage.parse_claude(text)["windows"][0]["used_percent"] == 4.2


@pytest.mark.skipif(sys.platform == "win32", reason="PTY requires POSIX")
@pytest.mark.parametrize("palette", ["Show plan", "❯ /other Show plan", " /usage Show plan"])
async def test_pty_never_submits_unverified_palette(tmp_path, palette):
    cli = tmp_path / "claude"
    marker = tmp_path / "submitted"
    cli.write_text(f'#!{sys.executable}\n' + f'''import os, tty
tty.setraw(0)
os.write(1, "❯\\r\\n".encode())
assert os.read(0, 6) == b"/usage"
os.write(1, {palette!r}.encode())
if os.read(0, 1) == b"\\r":
    open({str(marker)!r}, "w").close()
''')
    cli.chmod(0o700)
    assert await interactive_usage(str(cli), {"HOME": str(tmp_path)}, 1.5) is None
    assert not marker.exists()


@pytest.mark.skipif(sys.platform == "win32", reason="PTY requires POSIX")
async def test_pty_resolves_relative_profile_before_changing_directory(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    cli = tmp_path / "claude"
    marker = tmp_path / "profile"
    cli.write_text(f'#!{sys.executable}\n' + f'''import os
open({str(marker)!r}, "w").write(os.environ["CLAUDE_CONFIG_DIR"])
''')
    cli.chmod(0o700)
    assert await interactive_usage(str(cli), {"HOME": str(tmp_path), "CLAUDE_CONFIG_DIR": "profile-dir"}, 2) is None
    assert marker.read_text() == str(tmp_path / "profile-dir")


OPENDESIGN_PREFLIGHT = {
    "balanceUsd": "1.1000",
    "codingPlan": {
        "eligible": True,
        "tier": "go",
        "windows": [
            {"durationSeconds": 18000, "usedCredits": "32210", "limitCredits": "50000",
             "remainingCredits": "17790", "resetsAt": "2026-11-12T02:18:32.000Z"},
            {"durationSeconds": 604800, "usedCredits": "74282", "limitCredits": "150000",
             "remainingCredits": "75718", "resetsAt": "2026-11-18T11:18:32.000Z"},
        ],
    },
}


def _opendesign_entry(tmp_path, monkeypatch, entry):
    from nexus.llmhub.auth import CredentialStore

    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    store = CredentialStore(tmp_path / "home" / "auth.json")
    with store.locked():
        store.write("opendesign", entry)
    return store


@pytest.mark.parametrize("tier,plan", [("go", "Go"), ("plus", "Plus"), ("pro", "Pro"), ("max", "Max")])
def test_opendesign_parser_maps_windows_and_tier(tier, plan):
    result = usage.parse_opendesign({"codingPlan": OPENDESIGN_PREFLIGHT["codingPlan"] | {"tier": tier}})
    assert result["plan"] == plan
    assert result["notes"] == []
    first, second = result["windows"]
    assert (first["label"], first["kind"], first["period_seconds"]) == ("5-hour", "five_hour", 18000)
    assert first["used_percent"] == 64.42
    assert first["resets_at"] == int(usage.datetime.fromisoformat("2026-11-12T02:18:32+00:00").timestamp())
    assert (second["label"], second["kind"], second["period_seconds"]) == ("Weekly", "weekly", 604800)
    assert second["used_percent"] == 49.52
    assert second["resets_at"] == int(usage.datetime.fromisoformat("2026-11-18T11:18:32+00:00").timestamp())


def test_opendesign_parser_monthly_other_and_invalid_limits():
    result = usage.parse_opendesign({"codingPlan": {"eligible": True, "tier": "pro", "windows": [
        {"durationSeconds": 2592000, "usedCredits": "100", "limitCredits": "1000", "resetsAt": None},
        {"durationSeconds": 3600, "usedCredits": "50", "limitCredits": "100"},
        {"durationSeconds": 18000, "usedCredits": "10", "limitCredits": "0"},
        {"durationSeconds": 18000, "usedCredits": "10", "limitCredits": "-5"},
    ]}})
    assert result["plan"] == "Pro"
    monthly, hourly = result["windows"]
    assert (monthly["label"], monthly["kind"], monthly["used_percent"], monthly["resets_at"]) == ("Monthly", "monthly", 10.0, None)
    assert (hourly["label"], hourly["kind"]) == ("1-hour", "other")


@pytest.mark.parametrize("plan", [
    {"eligible": False, "tier": "go", "windows": OPENDESIGN_PREFLIGHT["codingPlan"]["windows"]},
    {"eligible": True, "tier": "go", "windows": []},
    None,
])
def test_opendesign_parser_no_plan_note(plan):
    data = {} if plan is None else {"codingPlan": plan}
    result = usage.parse_opendesign(data)
    assert result["windows"] == []
    assert result["notes"] == [usage.OPENDESIGN_NO_PLAN_NOTE]


async def test_opendesign_missing_control_key_note(tmp_path, monkeypatch):
    _opendesign_entry(tmp_path, monkeypatch, {"api_key": "sk-amr-only"})

    def handler(request):
        raise AssertionError("must not call amr-api without a control key")

    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        row = await usage._row("opendesign", client)
    assert row["windows"] == []
    assert row["notes"] == [usage.OPENDESIGN_NO_CONTROL_NOTE]
    assert row["error"] is None
    assert row["dashboard_url"] == "https://open-design.ai/cloud"
    assert "sk-amr-only" not in json.dumps(row)


async def test_opendesign_fetcher_reads_workspace_and_preflight(tmp_path, monkeypatch):
    _opendesign_entry(tmp_path, monkeypatch, {"api_key": "sk-amr-chat", "control_key": "vela_ctrl_secret"})
    seen = []

    def handler(request):
        seen.append(request)
        assert request.headers["authorization"] == "Bearer vela_ctrl_secret"
        assert request.headers["user-agent"] == "open-design-cli/1.0.0"
        assert request.headers["content-type"] == "application/json"
        assert "sk-amr-chat" not in str(request.headers)
        if request.url.path == "/api/v1/workspaces/current":
            return httpx.Response(200, json={"activeWorkspaceId": "ws-active"})
        assert request.url.path == "/api/v1/workspaces/ws-active/billing/preflight"
        return httpx.Response(200, json=OPENDESIGN_PREFLIGHT)

    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        row = await usage._row("opendesign", client)
    assert len(seen) == 2
    assert row["plan"] == "Go"
    assert [w["kind"] for w in row["windows"]] == ["five_hour", "weekly"]
    assert row["notes"] == [] and row["error"] is None
    assert row["dashboard_url"] == "https://open-design.ai/cloud"
    assert "vela_ctrl_secret" not in json.dumps(row)


@pytest.mark.parametrize("status", [401, 403])
async def test_opendesign_auth_error_asks_to_sign_in_again(tmp_path, monkeypatch, status):
    _opendesign_entry(tmp_path, monkeypatch, {"api_key": "sk-amr-chat", "control_key": "vela_ctrl_secret"})
    handler = lambda request: httpx.Response(status, json={"error": "nope"})
    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        row = await usage._row("opendesign", client)
    assert row["windows"] == [] and row["notes"] == []
    assert f"HTTP {status}" in row["error"]
    assert "sign in with Open Design again" in row["error"]
