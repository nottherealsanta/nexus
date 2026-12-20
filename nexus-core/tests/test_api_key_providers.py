"""J1–J3: API-key sign-ins, the OpenAI-compatible group and OpenDesign discovery."""

import asyncio

import httpx
import pytest

from nexus.llmhub import catalog
from nexus.llmhub.auth import SIGN_INS, AuthError, CredentialStore
from nexus.llmhub.chat import ChatProvider
from nexus.llmhub.providers import PROVIDERS, make
from nexus.llmhub.responses import ResponsesProvider


@pytest.mark.parametrize("pid,env", [("openai", "OPENAI_API_KEY"), ("groq", "GROQ_API_KEY"),
                                     ("nvidia", "NVIDIA_API_KEY"), ("opencode", "OPENCODE_API_KEY"),
                                     ("opendesign", "OPENDESIGN_API_KEY")])
def test_api_key_round_trip(tmp_path, monkeypatch, pid, env):
    monkeypatch.delenv(env, raising=False)
    auth = SIGN_INS[pid](CredentialStore(tmp_path / "auth.json"))
    assert not auth.logged_in()
    with pytest.raises(AuthError, match=env):
        asyncio.run(auth.headers())
    with pytest.raises(AuthError):
        auth.set_key("has space")
    auth.set_key("sk-test-123")
    assert auth.logged_in()
    assert asyncio.run(auth.headers())["authorization"] == "Bearer sk-test-123"
    auth.logout()
    assert not auth.logged_in()


def test_env_key_is_used_without_storing(tmp_path, monkeypatch):
    monkeypatch.setenv("GROQ_API_KEY", "gsk-env")
    auth = SIGN_INS["groq"](CredentialStore(tmp_path / "auth.json"))
    assert auth.logged_in()
    assert asyncio.run(auth.headers())["authorization"] == "Bearer gsk-env"
    assert not (tmp_path / "auth.json").exists()


def test_dialects():
    assert isinstance(make("openai", SIGN_INS["openai"](), "gpt-6.1-terra"), ResponsesProvider)
    for pid in ("groq", "nvidia", "opendesign"):
        assert isinstance(make(pid, SIGN_INS[pid](), "m"), ChatProvider)


def test_opendesign_models_from_models_endpoint():
    def handler(request: httpx.Request) -> httpx.Response:
        assert str(request.url) == "https://amr-link.open-design.ai/v1/models"
        assert request.headers["authorization"] == "Bearer od-key"
        return httpx.Response(200, json={"data": [{"id": "opendesign-pro"}, {"id": "text-embedding-3"}]})

    client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    models = asyncio.run(catalog.discover_opendesign("od-key", client=client, catalog_data={}))
    assert [m.ref for m in models] == ["opendesign/opendesign-pro"]


def test_opendesign_metadata_prefers_api_and_inherits_from_catalog():
    catalog_data = {
        "opencode-go": {"models": {
            "deepseek-v4.1-flash": {
                "reasoning": True,
                "reasoning_options": [{"type": "effort", "values": ["low", "high", "max", "xhigh"]}],
                "limit": {"context": 1_000_000, "output": 384_000},
                "cost": {"input": 0.12, "output": 0.48, "cache_read": 0.0024},
                "modalities": {"input": ["text", "image"], "output": ["text"]},
                "release_date": "2026-12-14",
            },
            "gpt-6-luna": {
                "reasoning": True,
                "reasoning_options": [{"type": "effort", "values": ["none", "low", "medium", "high", "xhigh", "max"]}],
                "limit": {"context": 1_050_000, "output": 128_000},
                "cost": {"input": 1.0, "output": 4.0},
                "modalities": {"input": ["text", "image"], "output": ["text"]},
            },
        }},
    }
    entries = [
        {"id": "deepseek-v4.1-flash-eco-1214", "context_length": 1_048_000,
         "max_completion_tokens": 32_000, "supports_reasoning": True,
         "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]}},
        {"id": "gpt-6-luna-1214", "supports_reasoning": True},
        {"id": "text-embedding-3"},
    ]

    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json={"data": entries})

    client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    models = asyncio.run(catalog.discover_opendesign("od-key", client=client, catalog_data=catalog_data))
    deepseek, luna = models
    assert deepseek.id == "deepseek-v4.1-flash-eco-1214"
    assert (deepseek.context, deepseek.max_output, deepseek.reasoning) == (1_048_000, 32_000, True)
    assert deepseek.efforts == ("low", "high", "max")
    assert deepseek.image_input is False  # the API modality wins over the catalog's image input
    assert (deepseek.input_cost, deepseek.output_cost, deepseek.cache_read_cost) == (0.12, 0.48, 0.0024)
    assert deepseek.released == "2026-12-14"

    assert luna.id == "gpt-6-luna-1214"
    assert (luna.context, luna.max_output, luna.reasoning, luna.image_input) == (1_050_000, 128_000, True, True)
    assert luna.efforts == ("low", "medium", "high", "max")  # only effort values the endpoint accepts


def test_opendesign_chat_sends_reasoning_effort():
    from nexus.llmhub.types import Request

    provider = make("opendesign", SIGN_INS["opendesign"](), "deepseek-v4.1-flash-1214")
    body = provider.body(Request("deepseek-v4.1-flash-1214", "system", (), reasoning_effort="high"))
    assert body["reasoning_effort"] == "high"


def test_opendesign_down_lists_nothing():
    def handler(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("refused")

    client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    assert asyncio.run(catalog.discover_opendesign("od-key", client=client, catalog_data={})) == []


def test_opendesign_list_models_only_when_connected(monkeypatch):
    class Auth:
        def __init__(self, connected: bool) -> None:
            self.connected = connected

        def logged_in(self) -> bool:
            return self.connected

        async def headers(self) -> dict[str, str]:
            return {"authorization": "Bearer od-key"}

    seen: list[str] = []

    async def fake_discover(api_key: str, *args, **kwargs):
        seen.append(api_key)
        return []

    monkeypatch.setattr(catalog, "discover_opendesign", fake_discover)
    monkeypatch.setattr("nexus.llmhub.hub.sign_in", lambda _pid: Auth(False))
    assert asyncio.run(catalog.list_models({}, "opendesign")) == [] and seen == []
    monkeypatch.setattr("nexus.llmhub.hub.sign_in", lambda _pid: Auth(True))
    assert asyncio.run(catalog.list_models({}, "opendesign")) == [] and seen == ["od-key"]


def test_slashed_model_ids_split_once():
    from nexus.llmhub.hub import split_ref

    assert split_ref("groq/openai/gpt-oss-120b") == ("groq", "openai/gpt-oss-120b")
    assert "opendesign" in PROVIDERS
