"""Fixtures for nx-services: generated with the Python modules they port (the specification).

Run from nexus-core with `.venv/bin/python crates/nx-services/tests/fixtures/generate.py`.
"""
from __future__ import annotations

import base64
import json
import os
import struct
import sys
import time
from datetime import datetime, UTC
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(ROOT))

from nexus.automations import condition, schedule  # noqa: E402

OUT = Path(__file__).resolve().parent


# -- schedule -----------------------------------------------------------------------------------------------------------

ZONES = ["America/New_York", "Europe/Berlin", "Australia/Sydney"]
CRONS = [
    "*/15 9-17 * * 1-5",
    "0 0 29 2 *",
    "0 12 * * 0",
    "30 2 * * *",       # through spring-forward and fall-back
    "30 1 * * *",       # ambiguous in fall-back
    "30 2 8-14 3 *",    # US spring transition window
    "30 1 25-31 10 *",
    "0 0 1 * 1",
]
TRANSITIONS = {
    "America/New_York": [(3, 8), (11, 1), (3, 9), (11, 2)],
    "Europe/Berlin": [(3, 29), (10, 25), (3, 30), (10, 26)],
    "Australia/Sydney": [(4, 5), (10, 4), (4, 6), (10, 5)],
}


def schedule_fixture() -> dict:
    original = os.environ.get("TZ")
    zones = {}
    for tz in ZONES:
        os.environ["TZ"] = tz
        time.tzset()
        cases = []
        instants = set()
        for year in (2025, 2026):
            for month in range(1, 13):
                instants.add(int(datetime(year, month, 1, 0, 7, 23, tzinfo=UTC).timestamp()))
            for month, day in TRANSITIONS[tz]:
                for hour in range(0, 12):
                    instants.add(int(datetime(year, month, day, hour, 17, 0, tzinfo=UTC).timestamp()))
        seed = 12345
        while len(instants) < 1200:
            seed = (seed * 1103515245 + 12345) & 0x7FFFFFFF
            instants.add(1719792000 + seed % (3 * 365 * 86400))
        for now in sorted(instants):
            for text in CRONS:
                cron = schedule.Cron.parse(text)
                before = datetime.fromtimestamp(now)
                try:
                    after = cron.next_after(before)
                    expected = after.timestamp()
                    if expected != expected:
                        expected = None
                except ValueError as exc:
                    expected = None
                    error = str(exc)
                    cases.append({"cron": text, "now": float(now), "error": error})
                    continue
                cases.append({"cron": text, "now": float(now), "expected": expected})
        # Schedule.next_after keeps only the local wall time for cron.
        sched_cases = []
        for now in sorted(instants)[::8]:
            for text in CRONS[:4]:
                sch = schedule.Schedule(cron=schedule.Cron.parse(text))
                sched_cases.append({"cron": text, "now": float(now),
                                    "expected": sch.next_after(float(now))})
        intervals = []
        for every, now, anchor in [(1800, 1000.0, None), (1800, 1000.0, 900.0), (1800, 10000.0, 900.0),
                                   (60, 1000.5, 999.0), (86400, 1_000_000.0, 1_000_000.0),
                                   (3600, 1000.0, 9999.0), (90, 5.0, None), (7200, 123456.75, 1000.0)]:
                sch = schedule.Schedule(every=every)
                intervals.append({"every": every, "now": now, "anchor": anchor,
                                  "expected": sch.next_after(now, anchor), "describe": sch.describe()})
        zones[tz] = {"cases": cases, "schedules": sched_cases, "intervals": intervals}
    if original is None:
        os.environ.pop("TZ", None)
    else:
        os.environ["TZ"] = original
    time.tzset()

    durations = []
    for value in ["30m", "1d", " 90s ", "6h", "0m", "30", "-1h", "1w", "5", "007m", "1_0m", "m", " ", "+5m"]:
        try:
            durations.append({"value": value, "seconds": schedule.parse_duration(value)})
        except ValueError as exc:
            durations.append({"value": value, "error": str(exc)})
    if original is None:
        os.environ.pop("TZ", None)
    else:
        os.environ["TZ"] = original
    time.tzset()
    intervals_parse = []
    for every, cron in [("30m", None), ("30s", None), (None, "* * * * *"), (None, "0 0 31 2 *"),
                        (None, None), ("30m", "* * * * *"), ("1m", None), (None, "*/15 * * * *")]:
        try:
            sch = schedule.Schedule.parse(every, cron)
            intervals_parse.append({"every": every, "cron": cron, "describe": sch.describe()})
        except ValueError as exc:
            intervals_parse.append({"every": every, "cron": cron, "error": str(exc)})
    cron_errors = []
    for text in ["* * * *", "60 * * * *", "*/0 * * * *", "a * * * *", "5-1 * * * *", "0 24 * * *",
                 "0 0 0 * *", "0 0 * 13 *", "0 0 * * 8", "1,,2 * * * *", "*/x * * * *", "5- */2 * * *",
                 "* * * * * ", "1-2-3 * * * *", "0 0 32 * *", " 0  0  1  1  1 ", 5, None]:
        try:
            cron = schedule.Cron.parse(text)
            cron_errors.append({"text": text, "weekdays": sorted(cron.weekdays),
                                "describe": schedule.Schedule(cron=cron).describe()})
        except ValueError as exc:
            cron_errors.append({"text": text, "error": str(exc)})
    return {"zones": zones, "durations": durations, "parse": intervals_parse, "crons": cron_errors}


# -- conditions ---------------------------------------------------------------------------------------------------------

RESULTS = [
    {"issues": [
        {"id": "A-1", "priority": "high", "status": "open", "labels": ["bug", "ui"], "points": 3, "ok": True,
         "note": None, "ratio": 1.5, "meta": {"who": "Zoë", "empty": ""}},
        {"id": "A-2", "priority": "low", "status": "open", "labels": [], "points": 8, "ok": False,
         "note": "n", "ratio": -2, "meta": {"who": "bob"}},
        {"id": "A-3", "priority": "urgent", "status": "done", "labels": ["wontfix"], "points": 0.5, "ok": True,
         "note": "x", "ratio": 0},
    ], "meta": {"total": 3, "name": "it's a \"test\"", "list": [1, 2, 3], "nested": {"k": ["v"]}}},
    {"items": [[1, 2], [3, 4]], "flag": True, "one": 1, "zero": 0, "empty": {}, "nil": None},
    "it is raining",
    ["a", "b", {"c": 1}],
    {"a": {"b": {"c": [{"d": "hit"}, {"d": "miss"}]}}, "x y": 5, "10": "ten"},
]

SELECTORS = [
    {"match": "$.issues[*]", "where": "@.priority in ['high', 'urgent']", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.status != 'done'", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.labels contains 'bug' and @.points >= 3 and not @.status == 'done'", "key": "@.id"},
    {"match": "$.issues[*]", "where": "(@.priority == 'low' or @.points < 5) and $.meta.total == 3", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.id", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.missing", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.missing != 'x'", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.missing == null", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.points > '2'", "key": "@.id"},
    {"match": "$.issues[*]", "where": "'A-' in @.id", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.status != 'done'", "key": "@.meta.who"},
    {"match": "$.issues[*]", "where": None, "key": "@.id"},
    {"match": "$.meta", "where": None, "key": None},
    {"match": "$", "where": None, "key": None},
    {"match": "$.issues[-1]['id']", "where": None, "key": None},
    {"match": "$.meta.*", "where": None, "key": None},
    {"match": "$.nope[*].x", "where": None, "key": None},
    {"match": "@.id", "where": None, "key": None},
    {"match": "$.items[*]", "where": None, "key": None},
    {"match": "$.items[0][1]", "where": None, "key": None},
    {"match": "$.a.b.c[*].d", "where": None, "key": None},
    {"match": "$['x y']", "where": None, "key": None},
    {"match": "$['10']", "where": None, "key": None},
    {"match": "$.empty[*]", "where": None, "key": None},
    {"match": "$.issues[*]", "where": "not (@.note == null)", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.ok", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.ok == true", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.ok == 1", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.ratio == 0", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.ratio < 2", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.ratio >= -2 and @.ratio <= 0", "key": "@.id"},
    {"match": "$.issues[*]", "where": "null", "key": "@.id"},
    {"match": "$.issues[*]", "where": "[]", "key": "@.id"},
    {"match": "$.issues[*]", "where": "[1, 2, 'x', true, null]", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.id in ['A-1', 'B-2']", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.id in 'A-1,A-2'", "key": "@.id"},
    {"match": "$.issues[*]", "where": "'A-1' in @.labels", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.meta contains 'who'", "key": "@.id"},
    {"match": "$.issues[*]", "where": "'who' in @.meta", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.labels in @.labels", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.points in [8, 0.5]", "key": "@.id"},
    {"match": "$.issues[*]", "where": "true or false and false", "key": "@.id"},
    {"match": "$.issues[*]", "where": "false and true or true", "key": "@.id"},
    {"match": "$.issues[*]", "where": "not not true", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.points != 3", "key": "@.id"},
    {"match": "$.issues[*]", "where": "\"high\" == @.priority", "key": "@.id"},
    {"match": "$.issues[*]", "where": "$.meta.name contains \"'s\"", "key": "@.id"},
    {"match": "$.meta['list'][*]", "where": "@ >= 2", "key": None},
    {"match": "$.issues[*]", "where": "@.points == 3.0", "key": "@.id"},
    {"match": "$.issues[*]", "where": "@.points == -3", "key": "@.id"},
    {"match": "$.meta.nested.k[*]", "where": None, "key": None},
    {"match": "$.issues[99]", "where": None, "key": None},
    {"match": "$[0]", "where": None, "key": None},
]

BAD_SELECTORS = [
    {"match": "issues", "where": None, "key": None},
    {"match": "$.", "where": None, "key": None},
    {"match": "$[", "where": None, "key": None},
    {"match": "$..x", "where": None, "key": None},
    {"match": "$.issues[*]", "where": "@.a ==", "key": None},
    {"match": "$.issues[*]", "where": "priority == 'high'", "key": None},
    {"match": "$.issues[*]", "where": "@.a == 'x' and", "key": None},
    {"match": "$.issues[*]", "where": "(@.a", "key": None},
    {"match": "$.issues[*]", "where": "@.a in [@.b]", "key": None},
    {"match": "$.issues[*]", "where": "", "key": None},
    {"match": "$.issues[*]", "where": "   ", "key": None},
    {"match": "$.issues[*]", "where": None, "key": "id"},
    {"match": 5, "where": None, "key": None},
    {"match": "$.issues[*]", "where": "@.a == 1 extra", "key": None},
    {"match": "$.issues[*]", "where": "@.a === 1", "key": None},
    {"match": "$.issues[*]", "where": "@.a = 1", "key": None},
    {"match": "$.issues[*]", "where": "'unterminated", "key": None},
    {"match": "$.issues[*]", "where": "@.a in [1,]", "key": None},
    {"match": "$.issues[*]", "where": "true == true", "key": None},
    {"match": "$.issues[*]", "where": "(true) == true", "key": None},
    {"match": "$.issues[*]", "where": "@.a < true", "key": None},
    {"match": "$.issues[*]", "where": "1 in [1, 2]", "key": None},
    {"match": "$.issues[*]", "where": "contains", "key": None},
    {"match": "$.issues[*]", "where": "not", "key": None},
    {"match": "$['']", "where": None, "key": None},
    {"match": "$['a\\'b']", "where": None, "key": None},
]


def condition_fixture() -> dict:
    cases = []
    for ri, result in enumerate(RESULTS):
        for spec in SELECTORS:
            try:
                selector = condition.Selector.parse(spec["match"], spec["where"], spec["key"])
                expected = selector.run(result)
                cases.append({"result": ri, "spec": spec, "expected": expected})
            except (condition.ConditionError, ValueError) as exc:
                cases.append({"result": ri, "spec": spec, "error": str(exc)})
    errors = []
    for spec in BAD_SELECTORS:
        try:
            selector = condition.Selector.parse(spec["match"], spec["where"], spec["key"])
            errors.append({"spec": spec, "result": selector.run(RESULTS[0])})
        except (condition.ConditionError, ValueError) as exc:
            errors.append({"spec": spec, "error": str(exc)})
    # Where expressions over the first issue directly (as test_where_expressions states them).
    issue = RESULTS[0]["issues"][0]
    exprs = ["@.priority in ['high', 'urgent']", "@.labels contains 'bug' and @.points >= 3 and not @.status == 'done'",
             "(@.priority == 'low' or @.points < 5) and $.meta.total == 3", "@.id", "@.missing",
             "@.missing != 'x'", "@.missing == null", "@.points > '2'", "'A-' in @.id", "@.status != 'done'"]
    holds = []
    for text in exprs:
        holds.append({"text": text, "holds": condition.Expression.parse(text).test(RESULTS[0], issue)})
    return {"results": RESULTS, "cases": cases, "errors": errors, "holds": holds}


# -- push ---------------------------------------------------------------------------------------------------------------

def push_fixture() -> dict:
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric import ec
    import http_ece
    import py_vapid
    from pywebpush import WebPusher

    receiver = ec.generate_private_key(ec.SECP256R1())
    receiver_pem = receiver.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption()).decode()
    p256dh = base64.urlsafe_b64encode(receiver.public_key().public_bytes(
        serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)).decode().rstrip("=")
    auth_raw = bytes(range(16))
    auth = base64.urlsafe_b64encode(auth_raw).decode().rstrip("=")
    payload = json.dumps({"title": "Fix tests", "body": "rm -rf build", "sessionId": "s1",
                          "tag": "permission:s1", "kind": "permission"}, separators=(",", ":"))
    subscription = {"endpoint": "https://push.example.test/abc", "keys": {"p256dh": p256dh, "auth": auth}}
    pusher = WebPusher(subscription)
    encoded = pusher.encode(payload.encode(), "aes128gcm")
    body = base64.b64encode(encoded["body"]).decode()
    ephemeral = ec.generate_private_key(ec.SECP256R1())
    ephemeral_pem = ephemeral.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption()).decode()
    salt = bytes(range(16, 32))
    deterministic = http_ece.encrypt(
        payload.encode(), salt=salt, private_key=ephemeral, dh=receiver.public_key(),
        auth_secret=auth_raw, version="aes128gcm")
    deterministic_hex = deterministic.hex()

    vapid = py_vapid.Vapid()
    vapid.generate_keys()
    private_pem = vapid.private_pem().decode()
    public = base64.urlsafe_b64encode(vapid.public_key.public_bytes(
        serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)).decode().rstrip("=")
    claims = {"sub": "mailto:nexus@example.com", "aud": "https://push.example.test",
              "exp": 2000000000}
    auth_header = vapid.sign(dict(claims))["Authorization"]
    return {"receiver": {"private_pem": receiver_pem, "p256dh": p256dh, "auth": auth, "auth_hex": auth_raw.hex()},
            "python_body": body, "payload": payload, "subscription": subscription,
            "vapid": {"private_pem": private_pem, "public_key": public},
            "claims": claims, "authorization": auth_header,
            "deterministic": {"ephemeral_pem": ephemeral_pem, "salt_hex": salt.hex(),
                              "body_hex": deterministic_hex}}


# -- pair ---------------------------------------------------------------------------------------------------------------

PAIR_LINKS = ["nexus://pair?url=http%3A%2F%2F10.0.0.2%3A4747&name=mac",
              "nexus://pair?url=http%3A%2F%2F192.168.1.20%3A4747&token=t%20k&name=mac",
              "nexus://pair?url=http%3A%2F%2F100.64.1.2%3A4747&token=ab%2Fcd%2B%3D&name=caf%C3%A9"]


def pair_fixture() -> dict:
    import io
    import segno
    out = []
    info = {"name": "mac", "token": "", "addresses": [
        {"transport": "LAN", "url": "http://10.0.0.2:4747", "link": PAIR_LINKS[0]}]}
    for text in PAIR_LINKS:
        code = segno.make(text, error="m")
        buffer = io.StringIO()
        code.terminal(out=buffer, compact=True, border=2)
        out.append({"text": text, "lines": buffer.getvalue().rstrip("\n").split("\n"), "version": code.version})
    from nexus import pair
    render = pair.render(info)
    render_no_qr = pair.render(info, qr=False)
    return {"links": [
        {"url": "http://192.168.1.20:4747", "token": "t k", "name": "mac", "link": PAIR_LINKS[1]},
        {"url": "http://100.64.1.2:4747", "token": "ab/cd+=", "name": "café", "link": PAIR_LINKS[2]},
        {"url": "http://10.0.0.2:4747", "token": "", "name": "mac", "link": PAIR_LINKS[0]},
    ], "info": info, "qr": out, "render": render, "render_no_qr": render_no_qr}


def main() -> None:
    for name, data in [("schedule.json", schedule_fixture()), ("condition.json", condition_fixture()),
                       ("push.json", push_fixture()), ("pair.json", pair_fixture())]:
        (OUT / name).write_text(json.dumps(data, ensure_ascii=False, separators=(",", ":")))
        print(name, (OUT / name).stat().st_size)


if __name__ == "__main__":
    main()
