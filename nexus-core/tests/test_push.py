import base64
import json
import stat
from pathlib import Path

import pytest
from pywebpush import WebPushException

from nexus.push import PushService, SessionInfo

SUB = {"endpoint": "https://push.example.test/abc", "keys": {"p256dh": "p256dh-value", "auth": "auth-value"}}


def _info(session_id: str = "s1", title: str = "Fix tests", root: str | None = None,
          root_title: str | None = None) -> SessionInfo:
    return SessionInfo(id=session_id, title=title, root_id=root or session_id, root_title=root_title or title)


def _decode(public_key: str) -> bytes:
    assert "=" not in public_key
    return base64.urlsafe_b64decode(public_key + "=" * (-len(public_key) % 4))


def test_vapid_key_is_generated_once_and_persisted(tmp_path: Path) -> None:
    service = PushService(tmp_path / "push")
    public = service.public_key()

    raw = _decode(public)
    assert len(raw) == 65 and raw[0] == 4  # uncompressed P-256 point
    assert public == PushService(tmp_path / "push").public_key()  # same key after a restart

    path = tmp_path / "push" / "vapid.json"
    stored = json.loads(path.read_text())
    assert stored["private_key"].startswith("-----BEGIN PRIVATE KEY-----")
    assert stored["public_key"] == public
    assert stat.S_IMODE(path.stat().st_mode) == 0o600


def test_subscribe_is_idempotent_per_endpoint_and_unsubscribe_removes(tmp_path: Path) -> None:
    service = PushService(tmp_path / "push")
    service.subscribe({**SUB, "expirationTime": None})
    service.subscribe(SUB)
    assert service.subscriptions() == [SUB]

    path = tmp_path / "push" / "subscriptions.json"
    assert json.loads(path.read_text()) == [SUB]
    assert stat.S_IMODE(path.stat().st_mode) == 0o600

    service.unsubscribe({"endpoint": SUB["endpoint"]})
    assert service.subscriptions() == []
    service.unsubscribe({"endpoint": SUB["endpoint"]})  # unknown endpoint is a no-op
    assert json.loads(path.read_text()) == []


@pytest.mark.parametrize("bad", [
    {}, {"endpoint": ""}, {"endpoint": "https://x", "keys": {}},
    {"endpoint": "https://x", "keys": {"p256dh": "k"}},
])
def test_bad_subscriptions_are_rejected(tmp_path: Path, bad: dict) -> None:
    service = PushService(tmp_path / "push")
    with pytest.raises((ValueError, TypeError)):
        service.subscribe(bad)
    if not bad.get("endpoint"):
        with pytest.raises(ValueError):
            service.unsubscribe(bad)


async def test_permission_and_question_events_send_notifications(tmp_path: Path) -> None:
    sent: list[tuple[dict, dict]] = []

    def sender(subscription, data, vapid, claims):
        sent.append((subscription, json.loads(data)))

    service = PushService(tmp_path / "push", sender=sender)
    service.subscribe(SUB)
    service.observe(
        {"type": "permission.asked", "session_id": "s1",
         "data": {"tool": "bash", "args": {"command": "rm -rf build"}}},
        session=lambda sid: _info(), busy=lambda root: False)
    service.observe(
        {"type": "question.asked", "session_id": "s1",
         "data": {"id": "q1", "questions": [{"id": "db", "question": "Which database?"}]}},
        session=lambda sid: _info(), busy=lambda root: False)
    await service.drain()

    assert [payload for _, payload in sent] == [
        {"title": "Fix tests", "body": "rm -rf build", "sessionId": "s1",
         "tag": "permission:s1", "kind": "permission"},
        {"title": "Fix tests", "body": "Which database?", "sessionId": "s1",
         "tag": "question:s1", "kind": "question"},
    ]


async def test_finished_sends_once_when_the_root_goes_idle(tmp_path: Path) -> None:
    sent: list[dict] = []

    def sender(subscription, data, vapid, claims):
        sent.append(json.loads(data))

    service = PushService(tmp_path / "push", sender=sender)
    service.subscribe(SUB)

    def info(sid):
        return _info("child", "Child task", root="root", root_title="Build the thing")

    service.observe({"type": "session.status", "session_id": "root", "data": {"status": "busy"}},
                    session=info, busy=lambda root: True)
    # A child finishing while the root still runs is not a finished notification.
    service.observe({"type": "session.status", "session_id": "child", "data": {"status": "idle"}},
                    session=info, busy=lambda root: True)
    await service.drain()
    assert sent == []

    service.observe({"type": "session.status", "session_id": "child", "data": {"status": "idle"}},
                    session=info, busy=lambda root: False)
    service.observe({"type": "session.status", "session_id": "child", "data": {"status": "idle"}},
                    session=info, busy=lambda root: False)
    await service.drain()

    assert sent == [{"title": "Build the thing", "body": "Finished", "sessionId": "root",
                     "tag": "finished:root", "kind": "finished"}]


async def test_failed_turn_sends_one_failure_push_with_the_error(tmp_path: Path) -> None:
    sent: list[dict] = []

    def sender(subscription, data, vapid, claims):
        sent.append(json.loads(data))

    service = PushService(tmp_path / "push", sender=sender)
    service.subscribe(SUB)

    def info(sid):
        return _info(sid, "Child task", root="root", root_title="Build the thing")

    service.observe({"type": "session.status", "session_id": "root", "data": {"status": "busy"}},
                    session=info, busy=lambda root: False)
    # The child's turn fails; the root's finish push reports the failure, once, when the root is idle.
    service.observe({"type": "session.error", "session_id": "child",
                     "data": {"kind": "provider", "message": "provider returned 500"}},
                    session=info, busy=lambda root: False)
    service.observe({"type": "session.status", "session_id": "child", "data": {"status": "idle"}},
                    session=info, busy=lambda root: False)
    service.observe({"type": "session.status", "session_id": "root", "data": {"status": "idle"}},
                    session=info, busy=lambda root: False)
    await service.drain()

    assert sent == [{"title": "Build the thing", "body": "Failed: provider returned 500",
                     "sessionId": "root", "tag": "finished:root", "kind": "finished"}]
    await service.close()


async def test_a_failure_does_not_leak_into_the_next_turn(tmp_path: Path) -> None:
    sent: list[dict] = []

    def sender(subscription, data, vapid, claims):
        sent.append(json.loads(data))

    service = PushService(tmp_path / "push", sender=sender)
    service.subscribe(SUB)

    def info(sid):
        return _info()

    for error in ({"kind": "auth", "message": "bad token"}, None):
        service.observe({"type": "session.status", "session_id": "s1", "data": {"status": "busy"}},
                        session=info, busy=lambda root: False)
        if error is not None:
            service.observe({"type": "session.error", "session_id": "s1", "data": error},
                            session=info, busy=lambda root: False)
        service.observe({"type": "session.status", "session_id": "s1", "data": {"status": "idle"}},
                        session=info, busy=lambda root: False)
    await service.drain()

    assert [payload["body"] for payload in sent] == ["Failed: bad token", "Finished"]
    await service.close()


async def test_failed_scheduled_send_sends_one_push(tmp_path: Path) -> None:
    sent: list[dict] = []

    def sender(subscription, data, vapid, claims):
        sent.append(json.loads(data))

    service = PushService(tmp_path / "push", sender=sender)
    service.subscribe(SUB)
    record = {"id": "ss1", "project": "proj_1", "project_name": "Design system", "state": "failed",
              "dismissed": False, "error": "provider auth failed", "session_id": None}

    def observe(record):
        service.observe({"type": "scheduled_send.updated", "data": {"scheduled_send": record}},
                        session=lambda sid: None, busy=lambda root: False)

    observe(record)
    observe({**record, "dismissed": False})  # a repeated update for the same record
    observe({**record, "dismissed": True})  # dismissing it is not a second notification
    await service.drain()

    assert sent == [{"title": "Scheduled message not sent", "body": "Design system: provider auth failed",
                     "sessionId": None, "tag": "scheduled:ss1", "kind": "scheduled"}]
    await service.close()


async def test_old_scheduled_send_without_project_name_falls_back_to_the_id(tmp_path: Path) -> None:
    sent: list[dict] = []

    def sender(subscription, data, vapid, claims):
        sent.append(json.loads(data))

    service = PushService(tmp_path / "push", sender=sender)
    service.subscribe(SUB)
    service.observe({"type": "scheduled_send.updated",
                     "data": {"scheduled_send": {"id": "ss1", "project": "proj_1", "project_name": None,
                                                 "state": "failed", "error": "interrupted"}}},
                    session=lambda sid: None, busy=lambda root: False)
    await service.drain()

    assert sent == [{"title": "Scheduled message not sent", "body": "proj_1: interrupted",
                     "sessionId": None, "tag": "scheduled:ss1", "kind": "scheduled"}]
    await service.close()


@pytest.mark.parametrize("state", ["pending", "sent", "cancelled"])
async def test_only_failed_scheduled_sends_notify(tmp_path: Path, state: str) -> None:
    sent: list[dict] = []

    def sender(subscription, data, vapid, claims):
        sent.append(json.loads(data))

    service = PushService(tmp_path / "push", sender=sender)
    service.subscribe(SUB)
    service.observe({"type": "scheduled_send.updated",
                     "data": {"scheduled_send": {"id": "ss1", "project": "proj_1", "state": state}}},
                    session=lambda sid: None, busy=lambda root: False)
    await service.drain()

    assert sent == []
    await service.close()


async def test_automation_notifications_link_to_run_and_preserve_message(tmp_path: Path) -> None:
    sent: list[dict] = []

    def sender(subscription, data, vapid, claims):
        sent.append(json.loads(data))

    service = PushService(tmp_path / "push", sender=sender)
    service.subscribe(SUB)
    for data in [
        {"id": "a1", "name": "Daily report", "title": "Report ready", "message": "First line\nSecond line",
         "session": "run1", "source": "agent"},
        {"id": "a1", "name": "Daily report", "message": "Run failed", "session": None, "source": "nexus"},
    ]:
        service.observe({"type": "automation.notified", "data": data},
                        session=lambda sid: None, busy=lambda root: False)
    await service.drain()

    assert len(sent) == 2
    tags = [payload.pop("tag") for payload in sent]
    assert all(tag.startswith("automation:") for tag in tags) and tags[0] != tags[1]
    assert sent == [
        {"title": "Report ready", "body": "First line\nSecond line", "sessionId": "run1", "kind": "automation"},
        {"title": "Daily report", "body": "Run failed", "sessionId": None, "kind": "automation"},
    ]
    await service.close()


class _Response:
    def __init__(self, status_code: int) -> None:
        self.status_code = status_code


@pytest.mark.parametrize("status", [404, 410])
async def test_expired_subscription_is_dropped(tmp_path: Path, status: int) -> None:
    def sender(subscription, data, vapid, claims):
        raise WebPushException("gone", response=_Response(status))

    service = PushService(tmp_path / "push", sender=sender)
    service.subscribe(SUB)

    assert await service.send_test() == {"sent": 0, "failed": 1}
    assert service.subscriptions() == []


async def test_other_failures_keep_the_subscription(tmp_path: Path) -> None:
    def sender(subscription, data, vapid, claims):
        raise WebPushException("server error", response=_Response(500))

    service = PushService(tmp_path / "push", sender=sender)
    service.subscribe(SUB)

    assert await service.send_test() == {"sent": 0, "failed": 1}
    assert service.subscriptions() == [SUB]


async def test_no_subscriptions_is_a_no_op(tmp_path: Path) -> None:
    calls: list[dict] = []

    def sender(subscription, data, vapid, claims):
        calls.append(json.loads(data))

    service = PushService(tmp_path / "push", sender=sender)
    service.observe({"type": "permission.asked", "session_id": "s1",
                     "data": {"tool": "bash", "args": {"command": "ls"}}},
                    session=lambda sid: _info(), busy=lambda root: False)
    await service.drain()
    assert await service.send_test() == {"sent": 0, "failed": 0}
    assert calls == []


@pytest.mark.parametrize("kind", ["rune-desktop", "rune-web", "tui", "other-client"])
async def test_recent_desktop_presence_suppresses_push_but_not_test(tmp_path, monkeypatch, kind):
    from nexus import push as push_module

    now = [1000.0]
    monkeypatch.setattr(push_module.time, "monotonic", lambda: now[0])
    sent = []
    service = PushService(tmp_path, sender=lambda sub, data, vapid, claims: sent.append(json.loads(data)))
    service.subscribe(SUB)
    service.record_presence(kind)
    service.observe({"type": "question.asked", "session_id": "s1", "data": {}},
                    session=lambda sid: _info(), busy=lambda root: False)
    await service.drain()
    assert sent == []
    assert await service.send_test() == {"sent": 1, "failed": 0}
    now[0] += push_module.PRESENCE_WINDOW
    service.observe({"type": "question.asked", "session_id": "s1", "data": {}},
                    session=lambda sid: _info(), busy=lambda root: False)
    await service.drain()
    assert [item["kind"] for item in sent] == ["test", "question"]
    await service.close()


async def test_phone_presence_does_not_suppress(tmp_path):
    sent = []
    service = PushService(tmp_path, sender=lambda sub, data, vapid, claims: sent.append(json.loads(data)))
    service.subscribe(SUB)
    service.record_presence("rune-phone")
    service.observe({"type": "question.asked", "session_id": "s1", "data": {}},
                    session=lambda sid: _info(), busy=lambda root: False)
    await service.drain()
    assert [item["kind"] for item in sent] == ["question"]
    await service.close()


async def test_push_http_endpoints(tmp_path: Path, monkeypatch) -> None:
    import httpx

    from nexus import push as push_module
    from nexus.server import build_app, make_runtime
    from nexus.store import Store

    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    sent: list[dict] = []

    def sender(subscription, data, vapid, claims):
        sent.append(json.loads(data))

    monkeypatch.setattr(push_module, "_webpush", sender)
    app = build_app(make_runtime(Store(tmp_path / "nexus.db")), token="t", url="http://test")
    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                                 headers={"authorization": "Bearer t"}) as client:
        vapid = await client.get("/api/push/vapid")
        assert vapid.status_code == 200
        assert len(_decode(vapid.json()["publicKey"])) == 65

        assert (await client.post("/api/push/subscriptions", json=SUB)).status_code == 204
        assert (await client.post("/api/push/subscriptions", json=SUB)).status_code == 204
        assert len(json.loads((tmp_path / "home" / "push" / "subscriptions.json").read_text())) == 1

        assert (await client.post("/api/presence", json={"client": "tui", "active": True})).status_code == 204
        for bad in [{}, {"client": 42, "active": True}, {"client": "", "active": True},
                    {"client": "x" * 129, "active": True}, {"client": "tui", "active": False},
                    {"client": "tui", "active": 1}]:
            assert (await client.post("/api/presence", json=bad)).status_code == 400
        test = await client.post("/api/push/test")
        assert test.json() == {"sent": 1, "failed": 0}
        assert sent[0]["kind"] == "test" and sent[0]["sessionId"] is None

        delete = {"endpoint": SUB["endpoint"]}
        assert (await client.request("DELETE", "/api/push/subscriptions", json=delete)).status_code == 204
        assert (await client.request("DELETE", "/api/push/subscriptions", json=delete)).status_code == 204
        assert (await client.post("/api/push/test")).json() == {"sent": 0, "failed": 0}

        assert (await client.post("/api/push/subscriptions", json={"endpoint": "x"})).status_code == 400
