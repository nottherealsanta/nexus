"""OpenDesign device sign-in and key storage, with mocked HTTP."""
import asyncio
import json
import stat

import httpx
import pytest

from nexus.llmhub.auth import SIGN_INS, AuthError, CredentialStore, OpenDesignAuth
from nexus.llmhub.auth import opendesign as opendesign_module

START_URL = f"{opendesign_module.API_BASE}/api/v1/cli/device-authorizations"
TOKEN_URL = f"{START_URL}/dev-1/token"


class Server:
    """Scripted endpoints. `script[url]` is a list of (status, json) answers, the last one repeating."""

    def __init__(self):
        self.script: dict[str, list[tuple[int, dict]]] = {}
        self.requests: list[httpx.Request] = []

    def called(self, url):
        return [r for r in self.requests if str(r.url) == url]

    def __call__(self, request: httpx.Request) -> httpx.Response:
        self.requests.append(request)
        answers = self.script.get(str(request.url))
        if answers is None:
            raise httpx.ConnectError(f"unscripted {request.url}")
        status, body = answers.pop(0) if len(answers) > 1 else answers[0]
        return httpx.Response(status, json=body)


@pytest.fixture
def server(monkeypatch, tmp_path):
    srv = Server()
    real = httpx.AsyncClient

    class Client(real):
        def __init__(self, *args, **kwargs):
            kwargs["transport"] = httpx.MockTransport(srv)
            super().__init__(*args, **kwargs)

    monkeypatch.setattr(httpx, "AsyncClient", Client)
    sleeps: list[float] = []

    async def sleep(seconds):
        sleeps.append(seconds)

    monkeypatch.setattr(opendesign_module.asyncio, "sleep", sleep)
    srv.sleeps = sleeps
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    monkeypatch.delenv("OPENDESIGN_API_KEY", raising=False)
    return srv


def _start(status=201, **extra):
    return (status, {
        "deviceId": "dev-1",
        "userCode": "ABCD-1234",
        "status": "pending",
        "expiresAt": "2099-01-01T00:00:00.000Z",
        "deviceSecret": "device-secret-1",
        "activationUrl": "https://open-design.ai/device?code=ABCD-1234",
        "pollIntervalSeconds": 5,
        **extra,
    })


def _approved(**extra):
    return (200, {
        "status": "approved",
        "runtimeKey": "sk-amr-runtime",
        "controlKey": "vela_ctrl_secret",
        "controlKeyId": "ctrl-id-1",
        "user": {"email": "person@example.com"},
        "apiUrl": "https://amr-link.open-design.ai/v1",
        "linkUrl": "https://open-design.ai/cloud",
        **extra,
    })


def _stored(tmp_path):
    return json.loads((tmp_path / "home" / "auth.json").read_text())


def test_opendesign_device_login_stores_runtime_and_control_keys(server, tmp_path):
    server.script[START_URL] = [_start()]
    server.script[TOKEN_URL] = [(200, {"status": "pending"}), _approved()]
    told: list[str] = []
    auth = OpenDesignAuth()
    assert not auth.logged_in()
    assert auth.methods == ("api_key", "device")
    assert auth.method_labels == {"device": "Sign in with Open Design"}
    assert SIGN_INS["opendesign"] is OpenDesignAuth

    asyncio.run(auth.login("device", told.append))

    assert told == ["Open https://open-design.ai/device?code=ABCD-1234 and enter code ABCD-1234"]
    start = server.called(START_URL)[0]
    assert start.method == "POST"
    assert start.headers["user-agent"] == "open-design-cli/1.0.0"
    assert start.headers["content-type"].startswith("application/json")
    body = json.loads(start.content)
    assert body["cliVersion"] == "nexus" and body["profile"] == "prod" and body["host"]
    polls = server.called(TOKEN_URL)
    assert len(polls) == 2
    assert [json.loads(r.content) for r in polls] == [{"deviceSecret": "device-secret-1"}] * 2
    assert server.sleeps == [5, 5]
    assert _stored(tmp_path) == {"opendesign": {
        "api_key": "sk-amr-runtime",
        "control_key": "vela_ctrl_secret",
        "control_key_id": "ctrl-id-1",
        "user_email": "person@example.com",
        "api_url": "https://amr-link.open-design.ai/v1",
    }}
    raw = (tmp_path / "home" / "auth.json").read_text()
    assert "device-secret-1" not in raw
    mode = stat.S_IMODE((tmp_path / "home" / "auth.json").stat().st_mode)
    assert mode == 0o600
    assert auth.logged_in() and auth.control_key() == "vela_ctrl_secret"
    assert asyncio.run(auth.headers())["authorization"] == "Bearer sk-amr-runtime"


@pytest.mark.parametrize("state,message", [
    ("expired", "expired"),
    ("consumed", "already used"),
    ("cancelled", "cancelled"),
    ("canceled", "cancelled"),
    ("denied", "denied"),
    ("rejected", "rejected"),
])
def test_opendesign_terminal_statuses_fail_and_store_nothing(server, tmp_path, state, message):
    server.script[START_URL] = [_start()]
    server.script[TOKEN_URL] = [(200, {"status": state})]
    auth = OpenDesignAuth()
    with pytest.raises(AuthError, match=message):
        asyncio.run(auth.login("device", lambda _: None))
    assert not auth.logged_in()
    assert not (tmp_path / "home" / "auth.json").exists()


@pytest.mark.parametrize("status", [401, 404, 410])
def test_opendesign_poll_http_terminal_statuses(server, tmp_path, status):
    server.script[START_URL] = [_start()]
    server.script[TOKEN_URL] = [(status, {})]
    auth = OpenDesignAuth()
    with pytest.raises(AuthError, match=f"HTTP {status}"):
        asyncio.run(auth.login("device", lambda _: None))
    assert not auth.logged_in()


@pytest.mark.parametrize("status", [502, 503, 504, 520, 524])
def test_opendesign_transient_poll_errors_retry(server, tmp_path, status):
    server.script[START_URL] = [_start()]
    server.script[TOKEN_URL] = [(status, {}), (status, {}), _approved()]
    auth = OpenDesignAuth()
    asyncio.run(auth.login("device", lambda _: None))
    assert len(server.called(TOKEN_URL)) == 3
    assert server.sleeps == [5, 5, 5]
    assert auth.control_key() == "vela_ctrl_secret"


def test_opendesign_transient_poll_errors_give_up(server, tmp_path):
    server.script[START_URL] = [_start()]
    server.script[TOKEN_URL] = [(502, {})]
    auth = OpenDesignAuth()
    with pytest.raises(AuthError, match="unavailable"):
        asyncio.run(auth.login("device", lambda _: None))
    assert len(server.called(TOKEN_URL)) == 4


def test_opendesign_rate_limit_backs_off(server, tmp_path):
    server.script[START_URL] = [_start()]
    server.script[TOKEN_URL] = [(429, {}), _approved()]
    auth = OpenDesignAuth()
    asyncio.run(auth.login("device", lambda _: None))
    assert server.sleeps == [5, 10]
    assert auth.logged_in()


def test_opendesign_start_failure_and_incomplete_approval(server, tmp_path):
    server.script[START_URL] = [(500, {})]
    auth = OpenDesignAuth()
    with pytest.raises(AuthError, match="could not start"):
        asyncio.run(auth.login("device", lambda _: None))
    server.script[START_URL] = [_start()]
    server.script[TOKEN_URL] = [(200, {"status": "approved", "runtimeKey": "sk-amr-only"})]
    with pytest.raises(AuthError, match="incomplete"):
        asyncio.run(auth.login("device", lambda _: None))
    assert not auth.logged_in()


def test_opendesign_pasted_key_preserves_control_key(server, tmp_path):
    server.script[START_URL] = [_start()]
    server.script[TOKEN_URL] = [_approved()]
    auth = OpenDesignAuth()
    asyncio.run(auth.login("device", lambda _: None))
    auth.set_key("sk-amr-pasted")
    entry = _stored(tmp_path)["opendesign"]
    assert entry["api_key"] == "sk-amr-pasted"
    assert entry["control_key"] == "vela_ctrl_secret"
    assert entry["control_key_id"] == "ctrl-id-1"
    assert entry["user_email"] == "person@example.com"
    assert entry["api_url"] == "https://amr-link.open-design.ai/v1"
    assert asyncio.run(auth.headers())["authorization"] == "Bearer sk-amr-pasted"
    with pytest.raises(AuthError):
        auth.set_key("has space")
    auth.logout()
    assert not auth.logged_in()
    assert "opendesign" not in (json.loads((tmp_path / "home" / "auth.json").read_text()) if (tmp_path / "home" / "auth.json").exists() else {})


def test_opendesign_pasted_key_alone_and_env(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    monkeypatch.delenv("OPENDESIGN_API_KEY", raising=False)
    auth = OpenDesignAuth(CredentialStore(tmp_path / "home" / "auth.json"))
    auth.set_key("sk-amr-pasted")
    assert _stored(tmp_path) == {"opendesign": {"api_key": "sk-amr-pasted"}}
    assert auth.control_key() is None
    monkeypatch.setenv("OPENDESIGN_API_KEY", "sk-amr-env")
    other = OpenDesignAuth(CredentialStore(tmp_path / "home2" / "auth.json"))
    assert other.logged_in()
    assert asyncio.run(other.headers())["authorization"] == "Bearer sk-amr-env"
