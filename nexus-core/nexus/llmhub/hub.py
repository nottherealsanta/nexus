"""Joins sign-ins (`auth/`) to the provider table (`providers.py`).

The only module that knows both, and the entry point the rest of core uses.
`connected()` lists providers with stored credentials; `provider_for("grok/grok-4.7")`
returns the provider and the bare model id. There is no default model: the one a session
uses is the user's last selection (see `Runtime.remembered_model`).
"""

from __future__ import annotations

from . import Provider, accounts
from .auth import SIGN_INS, sign_in_for
from .providers import PROVIDERS, make


def connected() -> list[str]:
    """Signed-in providers, each followed by its signed-in extra accounts."""
    from ..workers.registry import connected_ids
    out: list[str] = []
    for pid in PROVIDERS:
        if pid == "mock" or SIGN_INS[pid]().logged_in():
            out.append(pid)
        out += [a.id for a in accounts.list_accounts(pid) if a.state == "active" and sign_in_for(a.id).logged_in()]
    return out + connected_ids()


def split_ref(ref: str) -> tuple[str, str]:
    """`provider/model` → (provider, model). A bare model id means codex; the provider may be an extra account."""
    provider, sep, model = ref.partition("/")
    if not sep:
        return "codex", ref
    if provider == "claude-direct":
        provider = "claude"
    if accounts.find_base(provider) is None:
        raise ValueError(f"unknown provider {provider!r}; known: {', '.join(PROVIDERS)}")
    return provider, model


_SIGN_INS: dict[str, object] = {}


def sign_in(provider_id: str):
    """One sign-in object per provider or account per process, so access tokens are reused
    across turns instead of refreshing (and rotating) every time."""
    if provider_id not in _SIGN_INS:
        _SIGN_INS[provider_id] = sign_in_for(provider_id)
    return _SIGN_INS[provider_id]


def forget(provider_id: str) -> None:
    _SIGN_INS.pop(provider_id, None)


def sign_out(provider_id: str) -> None:
    sign_in(provider_id).logout()
    forget(provider_id)


def provider_for(ref: str) -> tuple[Provider, str]:
    provider_id, model = split_ref(ref)
    if provider_id in ("claude-code", "agy"):
        from ..workers.registry import ExternalProvider
        return ExternalProvider(provider_id), model
    base = accounts.base_of(provider_id)
    if accounts.is_removed(provider_id):
        raise accounts.AccountRemoved(f"{accounts.label_of(provider_id)} was removed; choose another model")
    auth = sign_in(provider_id) if base != "mock" else None
    return make(base, auth, model, instance=provider_id), model  # type: ignore[arg-type]
