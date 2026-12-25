"""The provider table: which wire dialect each provider speaks, where, and its
quirks as data (PLAN.md step 3).

| id       | dialect   | endpoint                              | models.dev id  |
| -------- | --------- | ------------------------------------- | -------------- |
| codex    | responses | chatgpt.com/backend-api/codex         | openai         |
| claude   | messages  | api.anthropic.com/v1                  | anthropic      |
| grok     | responses | cli-chat-proxy.grok.com/v1            | xai            |
| copilot  | chat      | api.githubcopilot.com                 | github-copilot |
| opencode | chat      | opencode.ai/zen/go/v1 (OpenCode Go)   | opencode-go    |
| openai   | responses | api.openai.com/v1 (API key)           | openai         |
| groq     | chat      | api.groq.com/openai/v1 (API key)      | groq           |
| nvidia   | chat      | integrate.api.nvidia.com/v1 (API key) | nvidia         |
| opendesign | chat    | amr-link.open-design.ai/v1 (API key)  | none (`/v1/models`) |

Credentials are not here: `make()` takes a header source from `nexus.llmhub.auth`.
"""

from __future__ import annotations

import os
from dataclasses import dataclass, replace
from typing import Literal

from . import Provider
from .chat import ChatProvider, ChatQuirks
from .responses import HeaderSource, ResponsesProvider, ResponsesQuirks


@dataclass(frozen=True, slots=True)
class ProviderInfo:
    id: str
    label: str
    dialect: Literal["responses", "chat", "messages", "agent-sdk", "scripted", "external-cli"]
    base_url: str
    catalog_id: str  # provider id on models.dev
    quirks: ResponsesQuirks | ChatQuirks | None
    verified: bool  # a live multi-step tool turn has run through this adapter


PROVIDERS: dict[str, ProviderInfo] = {
    "codex": ProviderInfo(
        "codex",
        "ChatGPT (Codex)",
        "responses",
        "https://chatgpt.com/backend-api/codex",
        "openai",
        ResponsesQuirks(encrypted_reasoning=True, replay_raw=True, prompt_cache_key=True, session_header="session-id",
                        thread_headers=True, instructions_in_input=True),
        verified=True,
    ),
    "claude": ProviderInfo(
        "claude", "Claude", "messages", "https://api.anthropic.com/v1", "anthropic", None,
        verified=True,
    ),
    "grok": ProviderInfo(
        "grok",
        "xAI (SuperGrok)",
        "responses",
        "https://cli-chat-proxy.grok.com/v1",
        "xai",
        ResponsesQuirks(session_header="x-grok-conv-id"),
        verified=True,
    ),
    "copilot": ProviderInfo(
        "copilot",
        "GitHub Copilot",
        "chat",
        "https://api.githubcopilot.com",
        "github-copilot",
        ChatQuirks(initiator_header=True, vision_header=True),
        verified=True,
    ),
    "opencode": ProviderInfo(
        "opencode",
        "OpenCode Go",
        "chat",
        "https://opencode.ai/zen/go/v1",
        "opencode-go",
        ChatQuirks(session_header="x-opencode-session"),
        verified=True,
    ),
    "openai": ProviderInfo(
        "openai",
        "OpenAI (API key)",
        "responses",
        "https://api.openai.com/v1",
        "openai",
        ResponsesQuirks(encrypted_reasoning=True, replay_raw=True, prompt_cache_key=True),
        verified=False,
    ),
    "groq": ProviderInfo(
        "groq", "Groq", "chat", "https://api.groq.com/openai/v1", "groq", ChatQuirks(),
        verified=True,
    ),
    "nvidia": ProviderInfo(
        "nvidia", "NVIDIA", "chat", "https://integrate.api.nvidia.com/v1", "nvidia", ChatQuirks(),
        verified=True,
    ),
    "opendesign": ProviderInfo(
        "opendesign", "OpenDesign", "chat", "https://amr-link.open-design.ai/v1", "opendesign", ChatQuirks(),
        verified=False,
    ),
}


if os.environ.get("NEXUS10_DEV", "").lower() in {"1", "true", "yes", "on"}:
    PROVIDERS["mock"] = ProviderInfo(
        "mock", "Offline mock", "scripted", "mock://", "mock", ChatQuirks(), verified=True
    )


def _dev_base() -> str | None:
    """Development only (the parity harness): where every provider is served instead, or None."""
    if os.environ.get("NEXUS10_DEV", "").lower() not in {"1", "true", "yes", "on"}:
        return None
    return os.environ.get("NEXUS_DEV_PROVIDER_BASE", "").rstrip("/") or None


if base := _dev_base():
    PROVIDERS.update({key: replace(info, base_url=f"{base}/{key}") for key, info in PROVIDERS.items() if key != "mock"})


def _dev_anthropic(auth: HeaderSource, name: str, base_url: str) -> Provider:
    """The Messages adapter has its URL built in; send it, and what it reports, to `base_url`."""
    import httpx

    from .anthropic import AnthropicProvider
    from .types import WireRequest

    url = f"{base_url}/messages"

    async def redirect(request: httpx.Request) -> None:
        request.url = httpx.URL(url)
        request.headers["host"] = request.url.netloc.decode("ascii")

    class DevAnthropic(AnthropicProvider):
        async def stream(self, req):
            async with httpx.AsyncClient(timeout=httpx.Timeout(300, connect=15), follow_redirects=False,
                                         event_hooks={"request": [redirect]}) as client:
                adapter = AnthropicProvider(auth, name=name, client=client)
                async for event in adapter.stream(req):
                    yield replace(event, url=url) if isinstance(event, WireRequest) else event

    return DevAnthropic(auth, name=name)


COPILOT_RESPONSES = ResponsesQuirks(encrypted_reasoning=True, replay_raw=True, prompt_cache_key=True,
                                    initiator_header=True, vision_header=True)


def copilot_uses_responses(model: str | None) -> bool:
    """Copilot serves its GPT models on `/responses` only (`/chat/completions` answers
    `unsupported_api_for_model`). models.dev marks those with `provider.npm = @ai-sdk/openai`."""
    if not model:
        return False
    try:
        from .catalog import _read_cache, cache_path

        # The shared parsed copy: this runs on the event loop at every model step, and the file is several MB.
        entry = _read_cache(cache_path())["github-copilot"]["models"][model]
        return (entry.get("provider") or {}).get("npm") == "@ai-sdk/openai"
    except (OSError, ValueError, KeyError, TypeError):
        return model.startswith(("gpt-5.", "gpt-6", "grok-", "mai-"))


def make(provider_id: str, auth: HeaderSource, model: str | None = None, *, instance: str | None = None) -> Provider:
    """The adapter for base provider `provider_id`; `instance` names the account and tags its reasoning."""
    info = PROVIDERS[provider_id]
    name = instance or info.id
    if info.dialect == "scripted":
        from ..mock.provider import MockProvider

        return MockProvider(model or "hello")
    if info.dialect == "messages":
        if _dev_base():
            return _dev_anthropic(auth, name, info.base_url)
        from .anthropic import AnthropicProvider

        return AnthropicProvider(auth, name=name)
    if provider_id == "copilot" and copilot_uses_responses(model):
        return ResponsesProvider(name, info.base_url, auth, COPILOT_RESPONSES)
    if isinstance(info.quirks, ResponsesQuirks):
        return ResponsesProvider(name, info.base_url, auth, info.quirks)
    base_url = (None if _dev_base() else getattr(auth, "base_url", None)) or info.base_url
    return ChatProvider(name, base_url, auth, info.quirks)
