"""Provider authentication. Each provider's sign-in lives here and hands the
LLM hub a header source (`async headers() -> dict`); adapters never see stored
credentials.

Every sign-in has the same shape: `methods`, `async login(method, notify)`,
`logged_in()`, `logout()` and `async headers()`.
"""
from __future__ import annotations

from .. import accounts
from .api_key import ApiKeyAuth, api_key_auth
from .claude import ClaudeAuth
from .claude_direct import ClaudeDirectAuth
from .codex import CodexAuth
from .copilot import CopilotAuth
from .errors import AuthError
from .grok import GrokAuth
from .opencode import OpenCodeAuth
from .opendesign import OpenDesignAuth
from .store import CredentialError, CredentialStore

SIGN_INS = {
    "codex": CodexAuth,
    "claude": ClaudeDirectAuth,
    "copilot": CopilotAuth,
    "grok": GrokAuth,
    "opencode": OpenCodeAuth,
    "openai": api_key_auth("openai", "OPENAI_API_KEY", "from platform.openai.com/api-keys"),
    "groq": api_key_auth("groq", "GROQ_API_KEY", "from console.groq.com/keys"),
    "nvidia": api_key_auth("nvidia", "NVIDIA_API_KEY", "from build.nvidia.com"),
    "opendesign": OpenDesignAuth,
}


def sign_in_for(account_id: str):
    """A new sign-in for a provider or one of its extra accounts."""
    base = accounts.base_of(account_id)
    return SIGN_INS[base]() if base == account_id else SIGN_INS[base](instance=account_id)


__all__ = ["SIGN_INS", "ApiKeyAuth", "AuthError", "ClaudeAuth", "CodexAuth", "CopilotAuth", "CredentialError", "CredentialStore", "GrokAuth", "OpenCodeAuth", "OpenDesignAuth", "sign_in_for"]
