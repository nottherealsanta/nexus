"""OpenDesign: pasted Cloud Key or "Sign in with Open Design" device sign-in.

Device sign-in talks JSON to `https://amr-api.open-design.ai`. On approval it
stores the runtime key (`sk-amr-…`, used for chat like a pasted key) and the
control key (`vela_ctrl_…`, used by `/api/usage`), plus account metadata. The
device secret is never stored or logged.
"""
from __future__ import annotations

import asyncio
import math
import socket
import time
from collections.abc import Callable, Mapping
from datetime import UTC, datetime
from typing import Any, ClassVar
from urllib.parse import quote

import httpx

from .. import accounts
from .api_key import ApiKeyAuth
from .errors import AuthError

ENTRY = "opendesign"
API_BASE = "https://amr-api.open-design.ai"
USER_AGENT = "open-design-cli/1.0.0"
MAX_RESPONSE_BYTES = 64 * 1024
RETRYABLE = frozenset({502, 503, 504, 520, 521, 522, 523, 524})
TERMINAL_STATUSES = frozenset({"expired", "consumed", "cancelled", "canceled", "denied", "rejected"})
TERMINAL_MESSAGES = {
    "expired": "the sign-in code expired; start again",
    "consumed": "this sign-in was already used; start again",
    "cancelled": "sign-in was cancelled",
    "canceled": "sign-in was cancelled",
    "denied": "sign-in was denied",
    "rejected": "sign-in was rejected",
}


def _number(value: Any) -> float | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, str):
        try:
            value = float(value)
        except ValueError:
            return None
    return float(value) if isinstance(value, (int, float)) and math.isfinite(value) else None


def _poll_interval(value: Any) -> float:
    number = _number(value)
    if number is None or number <= 0:
        return 5.0
    return min(max(number, 0.1), 60.0)


def _expires_at(value: Any) -> float:
    if isinstance(value, str) and value:
        try:
            moment = datetime.fromisoformat(value)
        except ValueError:
            moment = None
        if moment is not None:
            if moment.tzinfo is None:
                moment = moment.replace(tzinfo=UTC)
            return moment.timestamp()
    return time.time() + 900.0


class OpenDesignAuth(ApiKeyAuth):
    provider = "opendesign"
    env = "OPENDESIGN_API_KEY"
    hint = "Cloud Key from https://open-design.ai/cloud/dashboard → API keys"
    methods = ("api_key", "device")
    method_labels: ClassVar[dict[str, str]] = {"device": "Sign in with Open Design"}

    def control_key(self) -> str | None:
        entry = self.store.read(self.provider) or {}
        value = entry.get("control_key")
        return value if isinstance(value, str) and value else None

    def set_key(self, key: str) -> None:
        if not key or len(key) > 4096 or any(ch.isspace() for ch in key):
            raise AuthError(f"{self.provider}: that does not look like an API key")
        with self.store.locked():
            accounts.check_storable(self.base, self.provider)
            entry = dict(self.store.read(self.provider) or {})
            entry["api_key"] = key
            self.store.write(self.provider, entry)

    async def login(self, method: str = "api_key", notify: Callable[[str], None] = print) -> None:
        if method == "api_key":
            await super().login("api_key", notify)
            return
        if method != "device":
            raise AuthError(f"{self.provider}: sign-in methods are {', '.join(self.methods)}")
        await self._device_login(notify)

    @staticmethod
    async def _post(client: httpx.AsyncClient, url: str, body: Mapping[str, Any]) -> tuple[int, dict[str, Any]]:
        headers = {"user-agent": USER_AGENT, "content-type": "application/json", "accept": "application/json"}
        try:
            response = await client.post(url, json=dict(body), headers=headers, follow_redirects=False)
        except httpx.HTTPError as exc:
            raise AuthError("opendesign: sign-in request failed; check connectivity") from exc
        if len(response.content) > MAX_RESPONSE_BYTES:
            raise AuthError("opendesign: sign-in service returned an oversized response")
        try:
            payload = response.json()
        except ValueError:
            payload = {}
        return response.status_code, payload if isinstance(payload, dict) else {}

    def _store_approved(self, result: Mapping[str, Any]) -> None:
        runtime = result.get("runtimeKey")
        control = result.get("controlKey")
        if not isinstance(runtime, str) or not runtime or not isinstance(control, str) or not control:
            raise AuthError("opendesign: sign-in response was incomplete")
        user = result.get("user")
        email = user.get("email") if isinstance(user, Mapping) else None
        key_id = result.get("controlKeyId")
        with self.store.locked():
            accounts.check_storable(self.base, self.provider)
            entry = dict(self.store.read(self.provider) or {})
            entry.update({
                "api_key": runtime,
                "control_key": control,
                "control_key_id": key_id if isinstance(key_id, str) else "",
                "user_email": email if isinstance(email, str) else "",
            })
            api_url = result.get("apiUrl")
            if isinstance(api_url, str) and api_url:
                entry["api_url"] = api_url
            self.store.write(self.provider, entry)

    async def _device_login(self, notify: Callable[[str], None]) -> None:
        async with httpx.AsyncClient(timeout=20, follow_redirects=False) as client:
            status, start = await self._post(client, f"{API_BASE}/api/v1/cli/device-authorizations", {
                "cliVersion": "nexus",
                "host": socket.gethostname() or "nexus",
                "profile": "prod",
            })
            device_id = start.get("deviceId")
            user_code = start.get("userCode")
            device_secret = start.get("deviceSecret")
            activation = start.get("activationUrl")
            if status not in (200, 201) or not all(
                isinstance(value, str) and value for value in (device_id, user_code, device_secret, activation)
            ):
                raise AuthError(f"opendesign: could not start device sign-in (HTTP {status})")
            notify(f"Open {activation} and enter code {user_code}")
            interval = _poll_interval(start.get("pollIntervalSeconds"))
            deadline = _expires_at(start.get("expiresAt"))
            transient_failures = 0
            while time.time() < deadline:
                await asyncio.sleep(interval)
                status, result = await self._post(
                    client,
                    f"{API_BASE}/api/v1/cli/device-authorizations/{quote(device_id, safe='')}/token",
                    {"deviceSecret": device_secret},
                )
                if status in RETRYABLE:
                    transient_failures += 1
                    if transient_failures <= 3:
                        continue
                    raise AuthError(f"opendesign: sign-in service is unavailable (HTTP {status})")
                if status == 429:
                    interval = min(interval * 2, 60.0)
                    continue
                if status in (401, 404, 410):
                    raise AuthError(f"opendesign: the sign-in request expired or was cancelled (HTTP {status}); start again")
                if status >= 400:
                    raise AuthError(f"opendesign: sign-in failed (HTTP {status})")
                transient_failures = 0
                state = result.get("status")
                if state == "pending":
                    continue
                if isinstance(state, str) and state in TERMINAL_STATUSES:
                    raise AuthError(f"opendesign: {TERMINAL_MESSAGES[state]}")
                if state == "approved":
                    self._store_approved(result)
                    return
                raise AuthError(f"opendesign: sign-in failed (unexpected status {state!r})")
            raise AuthError("opendesign: sign-in timed out")
