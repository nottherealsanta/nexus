"""Web Push for an installed PWA: VAPID keys, subscriptions and notifications.

The phone's service worker can be woken while the app is closed, so Core sends a
small JSON notification over the browser's push service. This module only sends;
the event bus watcher in `server.py` observes root session finishes, approvals,
questions and automation notifications without coupling the turn loop to push.

State lives under `$NEXUS10_HOME/push/`: `vapid.json` (private key and the
public key browsers use as `applicationServerKey`) and `subscriptions.json`.
Both are mode 0600. Sending runs on a worker thread, never on the event loop and
never in a turn's way; a push service's 404/410 removes that subscription.
"""
from __future__ import annotations

import asyncio
import json
import logging
import os
import secrets
import threading
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from py_vapid import Vapid, b64urlencode
from pywebpush import WebPushException, webpush

from .paths import home

log = logging.getLogger(__name__)

# Apple's push service rejects some VAPID subjects. A real-looking mailto is
# accepted; deployments can override it with an explicit contact URL.
DEFAULT_SUBJECT = "mailto:nexus@example.com"
MAX_TITLE = 80
MAX_BODY = 200
QUEUE_MAX = 64
PRESENCE_WINDOW = 180


@dataclass(frozen=True)
class SessionInfo:
    """The little a notification needs to know about a session."""

    id: str
    title: str
    root_id: str
    root_title: str


@dataclass(frozen=True)
class Notification:
    kind: str  # permission | question | finished | automation | test
    title: str
    body: str
    session_id: str | None
    tag: str

    def payload(self) -> dict[str, Any]:
        return {"title": self.title, "body": self.body, "sessionId": self.session_id,
                "tag": self.tag, "kind": self.kind}


SessionLookup = Callable[[str | None], SessionInfo | None]
BusyLookup = Callable[[str], bool]
Sender = Callable[[dict[str, Any], str, Vapid, dict[str, str]], Any]


def _one_line(value: Any, limit: int) -> str:
    """The first non-empty line of `value`, clipped; objects and lists become compact JSON."""
    if isinstance(value, str):
        text = value
    elif value is None:
        return ""
    else:
        try:
            text = json.dumps(value, ensure_ascii=False)
        except (TypeError, ValueError):
            text = str(value)
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if not lines:
        return ""
    line = lines[0]
    if len(line) > limit:
        line = line[: limit - 1].rstrip() + "…"
    return line


def compact_approval(request: Mapping[str, Any]) -> str:
    """One line for an approval notification: the reason (as the clients show it), else
    the command, file, URL or first argument the tool asks about."""
    args = request.get("args") if isinstance(request.get("args"), dict) else {}
    line = _one_line(request.get("reason"), MAX_BODY) or _one_line(args.get("reason"), MAX_BODY)
    if line:
        return line
    tool = request.get("tool")
    if tool == "bash":
        line = _one_line(args.get("command") or args.get("cmd"), MAX_BODY)
    elif tool == "patch":
        patch = args.get("patch", args.get("input"))
        patch = patch if isinstance(patch, str) else ""
        for candidate in patch.splitlines():
            if candidate.startswith(("*** Update File:", "*** Add File:", "*** Delete File:")):
                line = _one_line(candidate.split(":", 1)[1], MAX_BODY)
                break
        line = line or _one_line(args.get("path"), MAX_BODY)
    else:
        for key in ("path", "file_path", "url", "query", "name"):
            line = _one_line(args.get(key), MAX_BODY)
            if line:
                break
    if not line and args:
        line = _one_line(next(iter(args.values())), MAX_BODY)
    return line or _one_line(tool, MAX_BODY) or "Nexus needs your approval"


def question_text(request: Mapping[str, Any]) -> str:
    """The first question, with a count when the agent asked more."""
    questions = request.get("questions")
    if not isinstance(questions, list) or not questions:
        return "Nexus has a question"
    first = questions[0] if isinstance(questions[0], dict) else {}
    text = _one_line(first.get("question"), MAX_BODY) or "Nexus has a question"
    if len(questions) > 1:
        text = _one_line(f"{text} (+{len(questions) - 1} more)", MAX_BODY)
    return text


def _write_json(path: Path, data: Any) -> None:
    """Write `data` atomically, mode 0600, creating the directory 0700."""
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    temp = path.parent / f".{path.name}-{secrets.token_hex(6)}.tmp"
    fd = os.open(temp, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(data, handle, separators=(",", ":"))
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temp, path)
    finally:
        temp.unlink(missing_ok=True)


def _read_json(path: Path) -> Any:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return None
    except (OSError, ValueError):
        log.warning("push: ignoring unreadable %s", path)
        return None


def _subscription(raw: Any) -> dict[str, Any]:
    """The browser's PushSubscription.toJSON(), keeping only what sending needs."""
    if not isinstance(raw, Mapping):
        raise TypeError("push subscription must be an object")
    endpoint = raw.get("endpoint")
    if not isinstance(endpoint, str) or not endpoint.strip():
        raise ValueError("push subscription needs a non-empty endpoint")
    keys = raw.get("keys")
    if not isinstance(keys, Mapping):
        raise TypeError("push subscription needs keys")
    p256dh, auth = keys.get("p256dh"), keys.get("auth")
    if not isinstance(p256dh, str) or not p256dh or not isinstance(auth, str) or not auth:
        raise ValueError("push subscription needs keys.p256dh and keys.auth")
    return {"endpoint": endpoint, "keys": {"p256dh": p256dh, "auth": auth}}


def _webpush(subscription: dict[str, Any], data: str, vapid: Vapid, claims: dict[str, str]) -> Any:
    return webpush(subscription, data=data, vapid_private_key=vapid, vapid_claims=claims,
                   content_encoding="aes128gcm", ttl=12 * 60 * 60, timeout=10)


class PushService:
    def __init__(self, directory: Path | None = None, *, sender: Sender | None = None,
                 subject: str | None = None) -> None:
        self.directory = directory
        self._sender = sender or _webpush
        self._subject = subject
        self._lock = threading.RLock()
        self._keys: Vapid | None = None
        self._subscriptions: dict[str, dict[str, Any]] | None = None
        self._busy_roots: set[str] = set()
        self._turn_errors: dict[str, str] = {}
        self._notified_sends: dict[str, None] = {}
        self.last_active: dict[str, float] = {}
        self._queue: asyncio.Queue[dict[str, Any] | None] | None = None
        self._worker: asyncio.Task[None] | None = None

    # -- storage ---------------------------------------------------------------

    @property
    def dir(self) -> Path:
        if self.directory is not None:
            return self.directory
        return home() / "push"

    @property
    def vapid_path(self) -> Path:
        return self.dir / "vapid.json"

    @property
    def subscriptions_path(self) -> Path:
        return self.dir / "subscriptions.json"

    @property
    def subject(self) -> str:
        return self._subject or os.environ.get("NEXUS_PUSH_SUBJECT") or DEFAULT_SUBJECT

    def _load_keys(self) -> Vapid:
        with self._lock:
            if self._keys is not None:
                return self._keys
            stored = _read_json(self.vapid_path)
            vapid: Vapid | None = None
            if isinstance(stored, Mapping) and isinstance(stored.get("private_key"), str):
                try:
                    vapid = Vapid.from_pem(stored["private_key"].encode())
                except Exception:  # noqa: BLE001 - a damaged file is replaced rather than breaking every send
                    log.warning("push: %s is not a usable VAPID key; generating a new one", self.vapid_path)
            if vapid is None:
                vapid = Vapid()
                vapid.generate_keys()
                _write_json(self.vapid_path, {
                    "private_key": vapid.private_pem().decode(),
                    "public_key": self._public_key(vapid),
                })
                log.info("push: generated VAPID keys at %s", self.vapid_path)
            self._keys = vapid
            return vapid

    @staticmethod
    def _public_key(vapid: Vapid) -> str:
        return b64urlencode(vapid.public_key.public_bytes(
            encoding=Encoding.X962, format=PublicFormat.UncompressedPoint))

    def public_key(self) -> str:
        """The base64url uncompressed P-256 point browsers pass as `applicationServerKey`."""
        return self._public_key(self._load_keys())

    def _stored_subscriptions(self) -> dict[str, dict[str, Any]]:
        with self._lock:
            if self._subscriptions is not None:
                return self._subscriptions
            stored = _read_json(self.subscriptions_path)
            subscriptions: dict[str, dict[str, Any]] = {}
            if isinstance(stored, list):
                for raw in stored:
                    try:
                        subscription = _subscription(raw)
                    except (TypeError, ValueError):
                        continue
                    subscriptions[subscription["endpoint"]] = subscription
            elif stored is not None:
                log.warning("push: ignoring malformed %s", self.subscriptions_path)
            self._subscriptions = subscriptions
            return subscriptions

    def subscribe(self, raw: Any) -> None:
        """Add or replace a browser subscription for its endpoint (idempotent)."""
        subscription = _subscription(raw)
        with self._lock:
            subscriptions = self._stored_subscriptions()
            subscriptions[subscription["endpoint"]] = subscription
            _write_json(self.subscriptions_path, list(subscriptions.values()))

    def unsubscribe(self, raw: Any) -> None:
        """Forget an endpoint; an unknown endpoint is a no-op."""
        endpoint = raw.get("endpoint") if isinstance(raw, Mapping) else None
        if not isinstance(endpoint, str) or not endpoint.strip():
            raise ValueError("push subscription needs a non-empty endpoint")
        with self._lock:
            subscriptions = self._stored_subscriptions()
            if subscriptions.pop(endpoint, None) is not None:
                _write_json(self.subscriptions_path, list(subscriptions.values()))

    def subscriptions(self) -> list[dict[str, Any]]:
        with self._lock:
            return list(self._stored_subscriptions().values())

    def _remove_if_present(self, endpoint: str) -> None:
        with self._lock:
            subscriptions = self._stored_subscriptions()
            if subscriptions.pop(endpoint, None) is not None:
                _write_json(self.subscriptions_path, list(subscriptions.values()))

    # -- event triggers --------------------------------------------------------

    def observe(self, event: Mapping[str, Any], *, session: SessionLookup, busy: BusyLookup) -> None:
        """Turn one bus event into a notification, mirroring the native client.

        `session` answers a session's title and root; `busy` says whether that
        root (or a child) is still running. A busy root finishing notifies the
        root's session once, as the native client does.
        """
        try:
            self._observe(event, session=session, busy=busy)
        except Exception:
            log.exception("push: failed to handle %s", event.get("type"))

    def _observe(self, event: Mapping[str, Any], *, session: SessionLookup, busy: BusyLookup) -> None:
        kind = event.get("type")
        data = event.get("data") if isinstance(event.get("data"), Mapping) else {}
        sid = event.get("session_id")
        if kind == "automation.notified":
            run_session = data.get("session")
            self._submit(Notification(
                kind="automation", title=_one_line(data.get("title"), MAX_TITLE)
                or _one_line(data.get("name"), MAX_TITLE) or "Automation",
                body=data.get("message") if isinstance(data.get("message"), str) else "",
                session_id=run_session if isinstance(run_session, str) and run_session else None,
                tag=f"automation:{secrets.token_hex(8)}"))
            return
        if kind == "permission.asked" and sid:
            info = session(sid)
            if info is not None:
                self._submit(Notification(
                    kind="permission", title=_one_line(info.title, MAX_TITLE) or "Nexus",
                    body=compact_approval(data), session_id=sid, tag=f"permission:{sid}"))
            return
        if kind == "question.asked" and sid:
            info = session(sid)
            if info is not None:
                self._submit(Notification(
                    kind="question", title=_one_line(info.title, MAX_TITLE) or "Nexus",
                    body=question_text(data), session_id=sid, tag=f"question:{sid}"))
            return
        if kind == "session.error" and sid:
            info = session(sid)
            if info is not None:
                message = _one_line(data.get("message"), MAX_BODY) or "Unknown error"
                self._turn_errors[info.root_id] = message
            return
        if kind == "scheduled_send.updated":
            self._observe_scheduled_send(data.get("scheduled_send"))
            return
        # The native client also checks turn.recovered and session create/update/delete; every
        # ordinary finish arrives here as session.status.
        if kind != "session.status" or not sid:
            return
        info = session(sid)
        if info is None:
            return
        root = info.root_id
        if data.get("status") == "busy":
            self._turn_errors.pop(root, None)
            self._busy_roots.add(root)
            return
        if data.get("status") != "idle" or root not in self._busy_roots or busy(root):
            return
        self._busy_roots.discard(root)
        error = self._turn_errors.pop(root, None)
        self._submit(Notification(
            kind="finished", title=_one_line(info.root_title, MAX_TITLE) or "Nexus",
            body=_one_line(f"Failed: {error}", MAX_BODY) if error is not None else "Finished",
            session_id=root, tag=f"finished:{root}"))

    def _observe_scheduled_send(self, record: Any) -> None:
        """A scheduled send that failed gets one notification; dismissing it later sends nothing."""
        if not isinstance(record, Mapping) or record.get("state") != "failed" or record.get("dismissed"):
            return
        ident = record.get("id")
        if not isinstance(ident, str) or not ident:
            return
        if ident in self._notified_sends:
            return
        self._notified_sends[ident] = None
        while len(self._notified_sends) > 256:
            self._notified_sends.pop(next(iter(self._notified_sends)))
        # `project_name` is the display name kept at create time; older rows only have the project id.
        project = _one_line(record.get("project_name"), MAX_TITLE) or _one_line(record.get("project"), MAX_TITLE)
        error = _one_line(record.get("error"), MAX_BODY) or "Unknown error"
        session_id = record.get("session_id")
        self._submit(Notification(
            kind="scheduled", title="Scheduled message not sent",
            body=_one_line(f"{project}: {error}" if project else error, MAX_BODY),
            session_id=session_id if isinstance(session_id, str) and session_id else None,
            tag=f"scheduled:{ident}"))

    # -- delivery --------------------------------------------------------------

    def record_presence(self, client: str) -> None:
        self.last_active[client] = time.monotonic()

    def _ensure_worker(self) -> None:
        if self._worker is not None and not self._worker.done():
            return
        self._queue = asyncio.Queue(maxsize=QUEUE_MAX)
        self._worker = asyncio.create_task(self._run(), name="push-sender")

    def _submit(self, notification: Notification) -> None:
        self._ensure_worker()
        assert self._queue is not None
        try:
            self._queue.put_nowait(notification.payload())
        except asyncio.QueueFull:
            log.warning("push: notification queue is full; dropping %s", notification.tag)

    async def _run(self) -> None:
        assert self._queue is not None
        while (payload := await self._queue.get()) is not None:
            try:
                await self._deliver(payload)
            except Exception:
                log.exception("push: delivery failed")
            finally:
                self._queue.task_done()

    async def close(self) -> None:
        if self._worker is None:
            return
        if self._queue is not None:
            try:
                self._queue.put_nowait(None)
            except asyncio.QueueFull:
                self._worker.cancel()
        try:
            await self._worker
        except asyncio.CancelledError:
            pass
        self._worker = None
        self._queue = None

    async def drain(self) -> None:
        """Wait until queued notifications have been delivered (tests and shutdown)."""
        if self._queue is not None:
            await self._queue.join()

    async def send_test(self) -> dict[str, int]:
        return await self._deliver(Notification(
            kind="test", title="Nexus", body="Test notification", session_id=None, tag="test").payload())

    async def _deliver(self, payload: dict[str, Any]) -> dict[str, int]:
        if payload.get("kind") != "test":
            now = time.monotonic()
            for client, last_active in list(self.last_active.items()):
                age = now - last_active
                if age >= PRESENCE_WINDOW:
                    del self.last_active[client]
                elif client != "rune-phone":
                    log.debug("push: suppressed for active %s (age %.1fs)", client, age)
                    return {"sent": 0, "failed": 0}
        subscriptions = self.subscriptions()
        if not subscriptions:
            return {"sent": 0, "failed": 0}
        results = await asyncio.gather(*(self._send(payload, sub) for sub in subscriptions))
        return {"sent": sum(1 for ok in results if ok), "failed": sum(1 for ok in results if not ok)}

    async def _send(self, payload: dict[str, Any], subscription: dict[str, Any]) -> bool:
        endpoint = subscription["endpoint"]
        try:
            await asyncio.to_thread(self._send_blocking, subscription, payload)
            return True
        except WebPushException as exc:
            if exc.status_code in (404, 410):
                await asyncio.to_thread(self._remove_if_present, endpoint)
                log.info("push: dropped expired subscription %s (%s)", endpoint, exc.status_code)
            else:
                log.warning("push: send to %s failed (%s): %s", endpoint, exc.status_code, exc)
            return False
        except Exception as exc:  # noqa: BLE001 - network and encoding failures are logged, not raised
            log.warning("push: send to %s failed: %s", endpoint, exc)
            return False

    def _send_blocking(self, subscription: dict[str, Any], payload: dict[str, Any]) -> Any:
        vapid = self._load_keys()
        return self._sender(subscription, json.dumps(payload, separators=(",", ":")), vapid,
                            {"sub": self.subject})
