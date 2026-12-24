"""Extra accounts per provider, in `<home>/accounts.json` (no secrets).

An account is a provider instance: `claude-2/<model>` uses the `claude` wire dialect and catalog with its
own credentials. The first account of a provider is the provider itself and has no record. Records are
kept after removal, so the number of an account that was ever active is never reused.

Functions that change the registry take blocking file locks, some of them the credential locks a token
refresh holds across a request: call them from a thread when an event loop is running.
"""
from __future__ import annotations

import fcntl
import os
import unicodedata
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import asdict, dataclass, replace
from typing import Any

from ..paths import home
from ..worker_labels import LABELS as WORKER_LABELS
from .auth.claude_direct_store import DirectStore
from .auth.errors import AuthError
from .auth.store import CredentialError, CredentialStore
from .providers import PROVIDERS

SHORT_NAMES = {"codex": "ChatGPT", "claude": "Claude", "grok": "Grok", "copilot": "Copilot", "opencode": "OpenCode",
               "openai": "OpenAI", "groq": "Groq", "nvidia": "NVIDIA", "opendesign": "OpenDesign"}
STATES = ("pending", "active", "removed")
MAX_LABEL = 40


class AccountsError(CredentialError, ValueError):
    """`accounts.json` is unreadable or not private."""


class AccountRemoved(ValueError):
    pass


@dataclass(frozen=True, slots=True)
class Account:
    id: str
    base: str
    label: str
    state: str

    @property
    def number(self) -> int:
        return int(self.id.rpartition("-")[2])


class _Registry(CredentialStore):
    def __init__(self) -> None:
        super().__init__(home() / "accounts.json")

    def _shape(self, data: Any) -> dict[str, Any]:
        for key, entry in (data.items() if isinstance(data, dict) else [("", None)]):
            base, _, number = key.rpartition("-")
            if not (base in SHORT_NAMES and number.isascii() and number.isdigit() and key == f"{base}-{int(number)}"
                    and int(number) >= 2 and isinstance(entry, dict) and entry.get("base") == base
                    and entry.get("state") in STATES and isinstance(entry.get("label"), str)):
                raise AccountsError(f"{self.path} is not a valid account registry")
        return data

    def records(self) -> dict[str, Account]:
        try:
            found = [Account(key, e["base"], e["label"], e["state"]) for key, e in self._read_all().items()]
        except AccountsError:
            raise
        except CredentialError as exc:
            raise AccountsError(str(exc)) from exc
        return {a.id: a for a in sorted(found, key=lambda a: (a.base, a.number))}

    def put(self, account: Account) -> Account:
        entry = asdict(account)
        del entry["id"]
        self.write(account.id, entry)
        return account

    @contextmanager
    def locked(self) -> Iterator[None]:
        self._ensure_dir()
        fd = os.open(self.path.parent / "accounts.lock", os.O_CREAT | os.O_RDWR, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX)
            yield
        finally:
            fcntl.flock(fd, fcntl.LOCK_UN)
            os.close(fd)


# Read on the event loop at every model step; another process may replace the file.
_cache: tuple[tuple[Any, ...], dict[str, Account]] | None = None


def _records() -> dict[str, Account]:
    global _cache
    registry = _Registry()
    try:
        info, parent = registry.path.lstat(), registry.path.parent.lstat()
    except FileNotFoundError:
        return {}
    key = (str(registry.path), info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns,
           parent.st_mode, parent.st_uid)
    if _cache is None or _cache[0] != key:
        _cache = (key, registry.records())
    return _cache[1]


def list_accounts(base: str | None = None) -> list[Account]:
    """Extra accounts, removed ones included, ordered by number within a provider."""
    return [a for a in _records().values() if base is None or a.base == base]


def get(account_id: str) -> Account | None:
    return _records().get(account_id)


def find_base(provider_id: str) -> str | None:
    if provider_id == "claude-direct":
        return "claude"
    if provider_id in PROVIDERS or provider_id in WORKER_LABELS:
        return provider_id
    account = get(provider_id)
    return account.base if account else None


def base_of(provider_id: str) -> str:
    base = find_base(provider_id)
    if base is None:
        raise ValueError(f"unknown provider {provider_id!r}; known: {', '.join(PROVIDERS)}")
    return base


def label_of(provider_id: str) -> str:
    base = base_of(provider_id)
    account = get(provider_id) if base != provider_id else None
    if account:
        return account.label
    return PROVIDERS[base].label if base in PROVIDERS else WORKER_LABELS[base]


def is_removed(provider_id: str) -> bool:
    if provider_id in PROVIDERS or provider_id in WORKER_LABELS:
        return False
    account = get(provider_id)
    return account is not None and account.state == "removed"


def _taken(records: dict[str, Account], but: str | None = None) -> set[str]:
    names = [*SHORT_NAMES.values(), *(p.label for p in PROVIDERS.values()), *WORKER_LABELS.values(),
             *(a.label for a in records.values() if a.state != "removed" and a.id != but)]
    return {name.casefold() for name in names}


def _clean_label(label: str, records: dict[str, Account], but: str | None = None) -> str:
    label = label.strip()
    if not label or len(label) > MAX_LABEL or any(unicodedata.category(c) in ("Cc", "Cs", "Zl", "Zp") for c in label):
        raise ValueError(f"an account name needs 1 to {MAX_LABEL} characters and no control characters")
    if label.casefold() in _taken(records, but):
        raise ValueError(f"the account name {label!r} is already used")
    return label


def _credentials(base: str) -> CredentialStore:
    return DirectStore() if base == "claude" else CredentialStore()


def _delete_credentials(base: str, account_id: str) -> None:
    from .hub import forget

    store = _credentials(base)
    if store.path.exists():
        with store.locked():
            if store.read(account_id) is not None:
                store.write(account_id, None)
    forget(account_id)


def create(base: str, label: str | None = None) -> Account:
    if base not in SHORT_NAMES:
        raise ValueError(f"{base!r} does not support more accounts")
    registry = _Registry()
    with registry.locked():
        records = registry.records()
        number = 2
        while f"{base}-{number}" in records:
            number += 1
        if label is None:
            default = label = f"{SHORT_NAMES[base]} {number}"
            extra = 2
            while label.casefold() in _taken(records):
                label, extra = f"{default} ({extra})", extra + 1
        account = Account(f"{base}-{number}", base, _clean_label(label, records), "pending")
        _delete_credentials(base, account.id)  # left behind by an earlier dropped sign-in
        return registry.put(account)


def _change(account_id: str, change: Callable[[Account, dict[str, Account]], Account]) -> Account:
    registry = _Registry()
    with registry.locked():
        records = registry.records()
        account = records.get(account_id)
        if account is None:
            raise ValueError(f"{account_id!r} is not an extra account")
        if account.state == "removed":
            raise AccountRemoved(f"{account.label} was removed")
        return registry.put(change(account, records))


def activate(account_id: str) -> Account:
    return _change(account_id, lambda a, _: replace(a, state="active"))


def rename(account_id: str, label: str) -> Account:
    return _change(account_id, lambda a, records: replace(a, label=_clean_label(label, records, a.id)))


def drop_pending(account_id: str) -> bool:
    """Forget an account whose first sign-in did not finish; False when it is not pending."""
    registry = _Registry()
    with registry.locked():
        account = registry.records().get(account_id)
        if account is None or account.state != "pending":
            return False
        registry.write(account_id, None)
        _delete_credentials(account.base, account_id)
    return True


def purge_pending() -> list[str]:
    return [a.id for a in list_accounts() if a.state == "pending" and drop_pending(a.id)]


def remove(account_id: str) -> None:
    """Delete the credentials and keep a `removed` record, so refs still parse. A pending account is dropped."""
    if drop_pending(account_id):
        return
    registry = _Registry()
    with registry.locked():
        account = registry.records().get(account_id)
        if account is None:
            raise ValueError(f"{account_id!r} is not an extra account")
        # Marked first: a sign-in that checks afterwards cannot write, an earlier write is deleted below.
        registry.put(replace(account, state="removed"))
        _delete_credentials(account.base, account_id)


def check_storable(base: str, account_id: str) -> None:
    """Refuse to store credentials for an extra account that was dropped or removed meanwhile.
    Call while holding the credential lock."""
    if account_id == base:
        return
    account = get(account_id)
    if account is None or account.state == "removed":
        raise AuthError(f"{base}: this account was removed; add it again")


def refuse_duplicate(base: str, account_id: str, entry: dict[str, Any], store: CredentialStore, first_key: str,
                     identity: Callable[[dict[str, Any]], tuple[str, str] | None]) -> None:
    """Fail when another account of `base` already holds this identity. Call while holding the credential lock."""
    new = identity(entry)
    own = store.read(first_key if account_id == base else account_id)
    if new is None or identity(own or {}) == new:
        return
    for other in (base, *(a.id for a in list_accounts(base) if a.state != "removed")):
        if other != account_id and identity(store.read(first_key if other == base else other) or {}) == new:
            name = SHORT_NAMES[base] if other == base else label_of(other)
            raise AuthError(f"{base}: already signed in as {name}")
