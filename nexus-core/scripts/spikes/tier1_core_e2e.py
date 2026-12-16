#!/usr/bin/env python3
"""Tier-1 Manager actions end to end: spoken WAVs -> real Core's LFM voice websocket -> real sessions.

Starts the real scripted-Manager Core (scripts/scripted_manager_core.py, `mock/manager_demo`) on a scratch home with
`manager.mode = "lfm"`, lets Core start the real LFM server, speaks each utterance (macOS `say`) into
`/api/manager/lfm/voice` and checks from Core itself: the session effect (API + event stream), the Manager episode
messages, whether the scripted Manager model ran (`manager.turn`/`message` events on the episode and the
`manager_audit` table), the `speak` text, and the latency.

    cd nexus-core
    uv run python scripts/spikes/tier1_core_e2e.py            # allow path, steps 1-6
    uv run python scripts/spikes/tier1_core_e2e.py --deny     # fresh home, "No, don't let auth refactor do that"

Needs the LFM runtime installed (`nexus voice lfm init`) and macOS. Never touches ~/.nexus.
"""
from __future__ import annotations

import argparse
import asyncio
import json
import os
import signal
import socket
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
import wave
from pathlib import Path

import httpx
import websockets

CORE = Path(__file__).resolve().parents[2]
SCENARIO = [
    # name, utterance, expectation
    ("status", "What's up?", "lfm_local"),
    ("relay", "Ask the dictation cue session whether it is still running", "relay"),
    ("answer", "For the flaky test, use SQLite", "answer"),
    ("allow", "Yes, let auth refactor run that", "allow"),
    ("luna", "Start a new session in nexus to add dark mode", "luna"),
    ("chat", "How's your day going?", "lfm_local"),
]
DENY = [("deny", "No, don't let auth refactor do that", "deny")]
SCENARIOS = {
    "main": SCENARIO,                                                  # steps 1-6
    "deny": DENY,                                                      # step 7
    "yes": [("bare_yes", "Yes", "allow")],                             # step 8
    "no": [("bare_no", "No", "deny")],                                 # step 9
    "option": [("option_two", "Option two", "answer")],                # step 10
}


def synth(text: str, directory: Path, name: str) -> bytes:
    aiff, wav = directory / f"{name}.aiff", directory / f"{name}.wav"
    subprocess.run(["say", "-o", str(aiff), text], check=True)
    subprocess.run(["afconvert", "-f", "WAVE", "-d", "LEI16@16000", "-c", "1", str(aiff), str(wav)], check=True)
    with wave.open(str(wav)) as w:
        raw = w.readframes(w.getnframes())
    import array
    pcm = array.array("h")
    pcm.frombytes(raw)
    floats = struct.pack(f"<{len(pcm)}f", *(s / 32768 for s in pcm))
    return floats


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class World:
    def __init__(self, home: Path):
        self.home, self.port = home, free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.events: list[dict] = []
        self.proc: subprocess.Popen | None = None
        self.http: httpx.AsyncClient | None = None
        self.stream_id = ""

    async def start(self) -> None:
        self.home.mkdir(parents=True, exist_ok=True)
        (self.home / "config.toml").write_text('[manager]\nenabled = true\nmode = "lfm"\nmodel = "mock/manager_demo"\n')
        env = {**os.environ, "NEXUS10_HOME": str(self.home), "NEXUS_PORT": str(self.port)}
        self.log = open(self.home / "core.log", "w")
        self.proc = subprocess.Popen(["uv", "run", "python", "scripts/scripted_manager_core.py"], cwd=CORE, env=env,
                                     stdout=self.log, stderr=subprocess.STDOUT, start_new_session=True)
        info = self.home / "daemon.json"
        for _ in range(300):
            if info.exists():
                break
            await asyncio.sleep(0.2)
        self.token = json.loads(info.read_text())["token"]
        self.auth = {"authorization": f"Bearer {self.token}"}
        self.http = httpx.AsyncClient(base_url=self.url, headers=self.auth, timeout=60)
        for _ in range(100):
            try:
                if (await self.http.get("/api/manager")).status_code == 200:
                    break
            except httpx.HTTPError:
                await asyncio.sleep(0.2)
        self.sse = asyncio.create_task(self.read_events())
        for _ in range(100):
            if self.stream_id:
                break
            await asyncio.sleep(0.1)

    async def read_events(self) -> None:
        async with self.http.stream("GET", "/api/event", timeout=None) as r:
            kind = None
            async for line in r.aiter_lines():  # ends with ReadError when Core stops
                if line.startswith("event:"):
                    kind = line[6:].strip()
                elif line.startswith("data:"):
                    try:
                        body = json.loads(line[5:])
                    except ValueError:
                        continue
                    if not isinstance(body, dict):
                        continue
                    body.setdefault("type", kind)
                    body["_t"] = time.time()
                    if body.get("type") == "server.connected" or "stream_id" in body and not self.stream_id:
                        self.stream_id = body.get("stream_id") or (body.get("properties") or {}).get("stream_id") or ""
                    self.events.append(body)

    async def sessions(self) -> dict[str, str]:
        rows = (await self.http.get("/api/session")).json()
        rows = rows if isinstance(rows, list) else rows.get("sessions", [])
        return {s["title"]: s["id"] for s in rows}

    async def messages(self, sid: str) -> list[dict]:
        return (await self.http.get(f"/api/session/{sid}/message")).json()

    def audit(self) -> list[tuple]:
        db = sqlite3.connect(f"file:{self.home / 'nexus.db'}?mode=ro", uri=True)
        try:
            return db.execute("select id, tool, target, heard, ok, result from manager_audit order by id").fetchall()
        finally:
            db.close()

    async def stop(self) -> None:
        if self.proc and self.proc.poll() is None:
            os.killpg(self.proc.pid, signal.SIGTERM)
            try:
                self.proc.wait(10)
            except subprocess.TimeoutExpired:
                os.killpg(self.proc.pid, signal.SIGKILL)
        if self.http:
            await self.http.aclose()


def text_of(message: dict) -> str:
    parts = message.get("parts") or message.get("content") or []
    if isinstance(parts, str):
        return parts
    return " ".join(p.get("text", "") for p in parts if isinstance(p, dict))


async def call_start(w: World) -> dict:
    r = await w.http.post("/api/manager/start", json={"stream_id": w.stream_id, "client_id": "tier1-e2e", "audio": True})
    if r.status_code >= 400 and "consent" in r.text.lower():
        await w.http.post("/api/manager/consent", json={"accept": True, "version": (await w.http.get("/api/manager")).json()["consent"]["version"]})
        r = await w.http.post("/api/manager/start", json={"stream_id": w.stream_id, "client_id": "tier1-e2e", "audio": True})
    return {"status": r.status_code, "body": r.json() if r.status_code < 500 else r.text}


async def wait_lfm(w: World) -> dict:
    for _ in range(900):
        s = (await w.http.get("/api/manager/lfm")).json()
        if s["state"] in ("ready", "error", "absent", "runtime_missing"):
            return s
        await asyncio.sleep(1)
    return s


async def utter(w: World, ws, turn: int, audio: bytes) -> dict:
    """Send audio; collect events until `done` for this turn. Returns timing, heard, speak."""
    seen: list[dict] = []
    t0 = time.time()
    await ws.send(struct.pack("<I", turn) + audio)  # one frame is one utterance (0.1-16 s)
    out = {"events": seen, "heard": None, "speak": None, "t_done": None, "t0": t0, "delegated": None}
    while True:
        m = await asyncio.wait_for(ws.recv(), timeout=240)
        if isinstance(m, bytes):
            continue
        e = json.loads(m)
        e["_t"] = time.time()
        seen.append(e)
        if e.get("type") in ("transcript", "heard") or "heard" in e:
            out["heard"] = e.get("heard") or e.get("text")
        if e.get("type") == "done":
            out["speak"], out["t_done"] = e.get("text"), time.time() - t0
            return out
        if e.get("type") == "error":
            out["error"] = e
            return out


def manager_events(w: World, since: float) -> list[dict]:
    return [e for e in w.events if e["_t"] >= since]


async def run(deny: bool, keep: bool, home_arg: str | None) -> int:
    home = Path(home_arg) if home_arg else Path(tempfile.mkdtemp(prefix="nexus-tier1-"))
    print(f"scratch home: {home}", flush=True)
    sys.stdout.reconfigure(line_buffering=True)
    wavs = Path(tempfile.mkdtemp(prefix="tier1-wav-"))
    steps = SCENARIOS[deny]
    audios = {n: synth(u, wavs, n) for n, u, _ in steps}
    w = World(home)
    results = []
    try:
        await w.start()
        sess = await w.sessions()
        print("sessions:", sess)
        print("call:", await call_start(w))
        lfm = await wait_lfm(w)
        print("lfm:", lfm)
        if lfm["state"] != "ready":
            return 2
        ep = (await w.http.get("/api/manager/session")).json()
        ep_id = ep["id"] if ep else None
        await asyncio.sleep(3)  # let the attention opening line run
        att = [e for e in w.events if "attention" in json.dumps(e).lower()]
        print("attention events at call start:", json.dumps(att)[:600])
        print("episode before:", ep_id)
        async with websockets.connect(f"ws://127.0.0.1:{w.port}/api/manager/lfm/voice?stream_id={w.stream_id}&token={w.token}",
                                      max_size=None) as ws:
            print("hello:", await ws.recv())
            for turn, (name, said, expect) in enumerate(steps, 1):
                before = {t: len(await w.messages(i)) for t, i in sess.items()}
                cur = (await w.http.get("/api/manager/session")).json()
                ep_before = len(await w.messages(cur["id"])) if cur else 0
                n_audit = len(w.audit())
                t_mark = time.time()
                r = await utter(w, ws, turn, audios[name])
                await asyncio.sleep(1.5)
                cur = (await w.http.get("/api/manager/session")).json()
                ep_now = cur["id"] if cur else None
                ep_msgs = await w.messages(ep_now) if ep_now else []
                new_ep = [(m.get("role"), text_of(m)[:160]) for m in ep_msgs[ep_before:]]
                audit = w.audit()[n_audit:]
                evs = manager_events(w, t_mark)
                kinds = sorted({e["type"] for e in evs if e.get("type")})
                effects = {}
                for t, i in sess.items():
                    msgs = await w.messages(i)
                    if len(msgs) > before[t]:
                        effects[t] = [(m.get("role"), m.get("origin"), text_of(m)[:120]) for m in msgs[before[t]:]]
                rep = [e for e in evs if e.get("type") in ("question.replied", "permission.replied", "manager.acted")]
                luna = any(m[0] == "tool" for m in new_ep)
                heard = audit[-1][3] if audit else None
                if heard is None:
                    for m in ep_msgs[ep_before:]:
                        if m.get("role") == "user" and "<user_said" in text_of(m):
                            heard = text_of(m).split(">", 2)[-1].split("</user_said")[0].strip()
                tools = [a[1] for a in audit if a[1] != "proactive"]
                kinds_ok = {e["type"] for e in evs}
                sp = r["speak"] or ""
                said_sent = [m for m in new_ep if m[0] == "assistant" and m[1]]
                relay_ok = any(o == "manager" and said in t or heard and heard in t for t, v in effects.items() for (_, o, _t) in v) if False else any(
                    o == "manager" and heard and heard.rstrip(".?") in tx for v in effects.values() for (_, o, tx) in v)
                verdict = {
                    "lfm_local": not tools and not new_ep and bool(sp),
                    "relay": tools == ["send_to_session"] and relay_ok and sp.startswith("Sent your words") and not luna,
                    "answer": tools == ["answer_question"] and "question.replied" in kinds_ok and sp.startswith("Answered") and not luna,
                    "allow": tools == ["decide_approval"] and "permission.replied" in kinds_ok and sp.startswith("Allowed") and not luna,
                    "deny": tools == ["decide_approval"] and "permission.replied" in kinds_ok and sp.startswith("Denied") and not luna,
                    "luna": luna and bool(sp) and not sp.startswith(("Answered", "Allowed", "Sent your")),
                }[expect]
                row = {"step": name, "said": said, "heard": heard, "expect": expect, "speak": r["speak"],
                       "latency_s": round(r["t_done"], 1) if r["t_done"] else None,
                       "target_effects": effects, "episode_new": new_ep, "audit": audit,
                       "replied_events": [{k: e.get(k) for k in ("type", "properties", "session_id") if k in e} for e in rep],
                       "event_kinds": kinds, "manager_model_ran": luna, "verdict": "PASS" if verdict else "FAIL",
                       "ws_events": [e for e in r["events"] if e.get("type") not in ("done", "text")]}
                results.append(row)
                print("\n=== STEP", name, "===", flush=True)
                print(json.dumps(row, indent=1, default=str)[:4000], flush=True)
        print("\nVERDICTS:", [(x["step"], x["verdict"], x["latency_s"]) for x in results])
        print("\nfinal audit:", json.dumps(w.audit(), default=str))
        print("final episode messages:")
        cur = (await w.http.get("/api/manager/session")).json()
        for m in (await w.messages(cur["id"]) if cur else []):
            print("  ", m.get("role"), m.get("origin"), text_of(m)[:200].replace("\n", " "))
        for t, i in sess.items():
            if t in ("Auth refactor", "Flaky test", "Dictation cue"):
                print(t, "pending approvals/questions:", (await w.http.get("/api/permission")).status_code if False else "")
        (home / "tier1_results.json").write_text(json.dumps(results, indent=1, default=str))
        return 0
    finally:
        w.sse.cancel()
        await w.stop()


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--deny", dest="deny", nargs="?", const="deny", default="main", choices=list(SCENARIOS),
                    help="scenario: main (default), deny, yes, no, option")
    ap.add_argument("--scenario", dest="deny", choices=list(SCENARIOS))
    ap.add_argument("--home")
    a = ap.parse_args()
    sys.exit(asyncio.run(run(a.deny, False, a.home)))
