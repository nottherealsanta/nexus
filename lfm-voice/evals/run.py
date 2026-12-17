"""Manager voice evaluation runner (plan 86 step 2).

Run from lfm-voice/:
    uv run python -m evals.run --mode text|audio2|audio --suite <name>

`--suite` is repeatable; names: chat, knowledge, longform, projects, sessions,
new-sessions, approvals, status, live-data, filler-noise, multiturn, tone,
robustness, or `all`. `audio2` is accepted as a mode name but the server has no
audio2 pipeline yet (plan 86 step 3); it fails clearly before starting a server.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import shlex
import shutil
import socket
import struct
import subprocess
import sys
import time
from datetime import date, datetime
from pathlib import Path

import numpy as np
import psutil

os.environ.setdefault("HF_HUB_OFFLINE", "1")
os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")

from . import checks as checks_mod
from . import report, synth
from .client import SimClient, TurnRecord

HERE = Path(__file__).resolve().parent
LFM = HERE.parent
OUT = HERE / "out"
SUITES_DIR = HERE / "suites"
REPORT_ROOT = HERE.parents[1]
DEFAULT_DIGEST = (
    "2 sessions need you: 'Flaky test' asked a question; 'Auth refactor' is waiting "
    "for an approval. 1 running: 'Dictation cue'."
)
SUITE_NAMES = ["chat", "knowledge", "longform", "projects", "sessions", "new-sessions",
               "approvals", "status", "live-data", "filler-noise", "multiturn", "tone", "robustness"]
SUITE_FILES = {
    "chat": "01-chat.json", "knowledge": "02-knowledge.json", "longform": "03-longform.json",
    "projects": "04-projects.json", "sessions": "05-sessions.json",
    "new-sessions": "06-new-sessions.json", "approvals": "07-approvals.json",
    "status": "08-status.json", "live-data": "09-live-data.json",
    "filler-noise": "10-filler-noise.json", "multiturn": "11-multiturn.json",
    "tone": "13-tone.json", "robustness": "14-robustness.json",
}
COHERE_MODEL_ID = "mlx-community/cohere-transcribe-2.0-nano-8bit"
COHERE_REVISION = "a672c2ff33b580749bd81473b4526a1a0b021e9f"


class CohereASR:
    def __init__(self):
        self.model = None
        self.cache: dict[str, str] = {}
        self.error = None
        try:
            from huggingface_hub import snapshot_download
            from mlx_audio.stt import load as load_stt

            path = snapshot_download(COHERE_MODEL_ID, revision=COHERE_REVISION)
            self.model = load_stt(str(path))
        except Exception as exc:
            self.error = f"{type(exc).__name__}: {exc}"

    def transcribe(self, x: np.ndarray | None) -> str | None:
        if x is None or len(x) < 800:
            return ""
        x = np.asarray(x, dtype=np.float32)
        if float(np.sqrt(np.mean(x ** 2))) < 1e-4:
            return ""
        if self.model is None:
            return None
        key = hashlib.sha1(x.tobytes()).hexdigest()
        if key not in self.cache:
            try:
                hyp = self.model.generate(x, language="en").text.strip()
            except Exception as exc:
                self.error = f"{type(exc).__name__}: {exc}"
                return None
            self.cache[key] = hyp
        return self.cache[key]


def decode_turn_audio(rec: dict, rate: int) -> np.ndarray | None:
    pcm = rec.get("pcm")
    if not pcm:
        return None
    x = np.frombuffer(bytes(pcm), dtype="<i2").astype(np.float32) / 32768.0
    if len(x) == 0:
        return None
    if rate != 16000:
        from scipy.signal import resample_poly
        import math

        g = math.gcd(rate, 16000)
        x = resample_poly(x, 16000 // g, rate // g).astype(np.float32)
    return x


def connect_ready(address: str, timeout: float = 240.0, proc: subprocess.Popen | None = None) -> SimClient:
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        if proc is not None and proc.poll() is not None:
            raise RuntimeError(f"server exited with code {proc.returncode}")
        try:
            return SimClient(address, ready_timeout=30.0)
        except Exception as exc:
            last = exc
            time.sleep(0.5)
    raise RuntimeError(f"server at {address} did not become ready: {type(last).__name__}: {last}")


def wait_port_open(port: int, proc: subprocess.Popen, timeout: float = 240.0) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"server exited early with code {proc.returncode}")
        with socket.socket() as s:
            s.settimeout(0.2)
            if s.connect_ex(("127.0.0.1", port)) == 0:
                return
        time.sleep(0.25)
    raise RuntimeError("timed out waiting for the server port")


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def start_server(mode: str, port: int, args) -> tuple[subprocess.Popen, Path]:
    (OUT).mkdir(parents=True, exist_ok=True)
    log_path = OUT / f"server-{port}.log"
    log = open(log_path, "w")
    env = os.environ.copy()
    env["LFM_MODEL"] = mode
    env["LFM_TOOLS"] = "manager"
    env["LFM_PORT"] = str(port)
    env["LFM_DELEGATE_TIMEOUT"] = str(args.delegate_timeout)
    env["LFM_BARGE"] = args.barge
    env["PYTHONUNBUFFERED"] = "1"
    env.setdefault("HF_HUB_OFFLINE", "1")
    cmd = [sys.executable, "-m", "lfm_voice", "serve", "--tools", "manager",
           "--port", str(port), "--barge", args.barge]
    proc = subprocess.Popen(cmd, cwd=str(LFM), env=env, stdout=log, stderr=subprocess.STDOUT)
    try:
        wait_port_open(port, proc)
    except Exception:
        log.flush()
        tail = log_path.read_text()[-2000:] if log_path.exists() else ""
        raise RuntimeError(f"failed to start server: {tail}")
    return proc, log_path


def server_rss_mb(proc: subprocess.Popen | None, p: psutil.Process | None) -> float | None:
    if proc is None:
        return None
    try:
        if p is None or p.pid != proc.pid:
            p = psutil.Process(proc.pid)
        total = p.memory_info().rss
        for child in p.children(recursive=True):
            try:
                total += child.memory_info().rss
            except psutil.Error:
                pass
        return round(total / (1024 * 1024), 1)
    except psutil.Error:
        return None


def item_status(item: dict) -> tuple[str, int]:
    pending = int(item.get("pending", 0) or 0)
    if "digest" in item:
        digest = DEFAULT_DIGEST if item["digest"] else ""
    elif pending > 0:
        digest = DEFAULT_DIGEST
    else:
        digest = ""
    return digest, pending


def synth_audio(item: dict, voice_hint: str | None = None):
    audio, path, meta = synth.synth_item(item, voice_hint=voice_hint)
    return np.asarray(audio, dtype=np.float32), path, meta


def make_row(suite_name: str, item: dict, turn: dict | None, turn_index: int, rec: TurnRecord | dict,
             *, transcript: str | None, retranscript: str | None, rss: float | None,
             meta: dict, judge, turn_audio=None, extra: dict | None = None) -> dict:
    d = rec.to_dict() if isinstance(rec, TurnRecord) else dict(rec)
    item_view = dict(item)
    if turn is not None:
        # Merge turn-level expectations/checks over conversation defaults.
        for key in ("expected", "checks", "pending", "digest", "delegate_reply", "transcript", "wav", "text", "condition"):
            if key in turn:
                item_view[key] = turn[key]
    input_text = item_view.get("transcript") or item_view.get("text") or ""
    if d.get("input_text"):
        input_text = d["input_text"]
    spoken = (d.get("done_text") or "").strip()
    if not spoken and d.get("text_events"):
        spoken = (d["text_events"][-1] or "").strip()
    d["done_text"] = d.get("done_text")
    chk = checks_mod.check_turn(item_view, {**d, "pcm": bool(d.get("pcm"))}, transcript=transcript,
                                retranscript=retranscript, server_rss_mb=rss, judge=judge)
    if extra:
        for k, v in extra.items():
            if k == "force_failures":
                chk["failures"].extend(v)
                chk["pass"] = False
    row = {
        "suite": suite_name,
        "item_id": item.get("id"),
        "turn_index": turn_index,
        "input_text": input_text,
        "expected": item_view.get("expected"),
        "transcript": transcript,
        "route": chk.get("route"),
        "spoken_text": spoken,
        "retranscript": retranscript,
        "first_audio_ms": d.get("first_audio_ms"),
        "total_ms": d.get("total_ms"),
        "audio_duration_s": d.get("audio_duration_s"),
        "played_ms": d.get("played_ms"),
        "barge_sent_at_ms": d.get("barge_sent_at_ms"),
        "barge_received_ms": d.get("barge_received_ms"),
        "cancel_sent_at_ms": d.get("cancel_sent_at_ms"),
        "cancel_received_ms": d.get("cancel_received_ms"),
        "rss_mb": rss,
        "mlx_memory_mb": None,
        "delegate_heard": d.get("delegate") or None,
        "tools": d.get("tools") or [],
        "error": d.get("error"),
        "text_events": d.get("text_events") or [],
        "checks": chk,
        "input_meta": meta,
        "provenance": {k: v for k, v in d.items() if k not in ("pcm",)},
    }
    if item_view.get("tone"):
        row["tone"] = item_view.get("tone")
    if extra:
        row.update({k: v for k, v in extra.items() if k != "force_failures"})
    return row


class Runner:
    def __init__(self, args, address: str, proc: subprocess.Popen | None, asr: CohereASR, judge):
        self.args = args
        self.address = address
        self.proc = proc
        self.asr = asr
        self.judge = judge
        self.ps = None
        self.rows: list[dict] = []
        self.voices_used: set[str] = set()
        self.wavs_used: set[str] = set()
        self.notes: list[str] = []
        self.peak_rss = None

    def rss(self):
        val = server_rss_mb(self.proc, self.ps)
        if val is not None:
            self.ps = psutil.Process(self.proc.pid) if self.ps is None else self.ps
            self.peak_rss = val if self.peak_rss is None else max(self.peak_rss, val)
        return val

    def note_meta(self, meta: dict) -> None:
        if meta.get("voice"):
            self.voices_used.add(meta["voice"])
        if meta.get("wav") or "recorded" in (meta.get("source") or ""):
            self.wavs_used.add(meta.get("source") or str(meta.get("wav")))

    def run_simple_turn(self, client: SimClient, turn_id: int, item: dict, *, input_text: str | None = None,
                        delegate_reply: str | None = None, **kwargs) -> tuple[TurnRecord, np.ndarray, dict]:
        audio, path, meta = synth_audio(item)
        self.note_meta(meta)
        rec = client.run_turn(
            turn_id, audio, input_text=input_text if input_text is not None else (item.get("transcript") or item.get("text") or ""),
            delegate_reply=delegate_reply if delegate_reply is not None else (item.get("delegate_reply") or "Here is the result from Nexus."),
            **kwargs,
        )
        return rec, audio, meta

    def record_row(self, suite_name: str, item: dict, turn: dict | None, turn_index: int, rec: TurnRecord | dict,
                   input_audio: np.ndarray | None, meta: dict, *, extra: dict | None = None,
                   transcript_override: str | None = None, retranscript_override: str | None = None) -> dict:
        item_view = dict(item)
        if turn is not None:
            item_view.update({k: v for k, v in turn.items() if k in ("text", "transcript", "wav", "kind")})
        d = rec.to_dict() if isinstance(rec, TurnRecord) else dict(rec)
        if isinstance(rec, TurnRecord):
            d["pcm"] = bytes(rec.pcm)
        transcript = transcript_override if transcript_override is not None else self.asr.transcribe(input_audio)
        rate = d.get("rate", 24000)
        out_audio = decode_turn_audio(d, rate)
        retranscript = retranscript_override if retranscript_override is not None else (
            self.asr.transcribe(out_audio) if out_audio is not None else None
        )
        row = make_row(suite_name, item, turn, turn_index, d, transcript=transcript,
                       retranscript=retranscript, rss=self.rss(), meta=meta, judge=self.judge,
                       extra=extra)
        self.rows.append(row)
        c = row["checks"]
        print(
            f"[{suite_name}/{item.get('id')}#{turn_index}] route={row['route']} exp={row['expected']} "
            f"pass={c.get('pass')} first={row['first_audio_ms']}ms total={row['total_ms']}ms "
            f"audio={row['audio_duration_s']}s spoken={(row['spoken_text'] or '')[:90]!r} "
            f"fails={c.get('failures')}",
            flush=True,
        )
        return row

    def run_single(self, suite_name: str, item: dict) -> None:
        kind = item.get("kind", "speech")
        if item.get("skip_default") and not self.args.include_soak:
            self.rows.append({"suite": suite_name, "item_id": item.get("id"), "skipped": True,
                              "reason": "30-minute soak is opt-in with --include-soak",
                              "checks": None, "expected": item.get("expected")})
            print(f"[{suite_name}/{item.get('id')}] SKIPPED (opt-in soak)", flush=True)
            return
        if kind == "soak_30min":
            self.run_soak(suite_name, item)
            return
        if kind == "rapid_turns":
            self.run_rapid(suite_name, item)
            return
        if kind == "disconnect_mid_turn":
            self.run_disconnect(suite_name, item)
            return
        if kind == "clip_16s":
            item = dict(item)
            audio, path, meta = synth_audio(item)
            self.note_meta(meta)
            if len(audio) < 16 * 16000:
                audio = np.pad(audio, (0, 16 * 16000 - len(audio)))
            audio = audio[:16 * 16000]
            client = connect_ready(self.address, proc=self.proc)
            try:
                digest, pending = item_status(item)
                client.set_status(digest, pending)
                rec = client.run_turn(1, audio, input_text=item.get("text", ""),
                                      delegate_reply=item.get("delegate_reply", "Here is the result from Nexus."))
                self.record_row(suite_name, item, None, 1, rec, audio, meta)
            finally:
                client.close()
            return
        if kind == "clip_0.1s":
            item = dict(item)
            audio, path, meta = synth_audio(item)
            self.note_meta(meta)
            n = int(0.1 * 16000)
            audio = (audio[:n] if len(audio) >= n else np.pad(audio, (0, n - len(audio)))).astype(np.float32)
            client = connect_ready(self.address, proc=self.proc)
            try:
                client.set_status("", 0)
                rec = client.run_turn(1, audio, input_text=item.get("text", ""),
                                      delegate_reply="Here is the result from Nexus.")
                self.record_row(suite_name, item, None, 1, rec, audio, meta,
                                extra={"clip_seconds": 0.1})
            finally:
                client.close()
            return
        if kind in ("manager_timeout", "manager_error"):
            item = dict(item)
            client = connect_ready(self.address, proc=self.proc)
            try:
                digest, pending = item_status(item)
                client.set_status(digest, pending)
                auto = kind != "manager_timeout"
                delegate_reply = "" if kind == "manager_error" else "Here is the result from Nexus."
                rec, audio, meta = self.run_simple_turn(
                    client, 1, item, auto_delegate=auto, delegate_reply=delegate_reply,
                    timeout=max(20.0, self.args.delegate_timeout + 10.0),
                )
                survives = True
                if kind == "manager_error":
                    # Verify the server still answers a fresh connection after the error path.
                    probe = connect_ready(self.address, proc=self.proc)
                    try:
                        probe.set_status("", 0)
                        p_audio, _, _ = synth_audio({"id": "probe", "text": "Hi there."})
                        p_rec = probe.run_turn(1, p_audio, input_text="Hi there.", timeout=30)
                        survives = p_rec.done_text is not None and p_rec.error is None
                    finally:
                        probe.close()
                    if not survives:
                        self.record_row(suite_name, item, None, 1, rec, audio, meta,
                                        extra={"force_failures": ["server_did_not_survive"],
                                               "server_survived": False})
                        return
                self.record_row(suite_name, item, None, 1, rec, audio, meta,
                                extra={"server_survived": survives} if kind == "manager_error" else None)
            finally:
                client.close()
            return
        # Normal single turn (fresh connection per item, stateless unless item says otherwise).
        item = dict(item)
        audio, path, meta = synth_audio(item)
        self.note_meta(meta)
        client = connect_ready(self.address, proc=self.proc)
        try:
            digest, pending = item_status(item)
            client.set_status(digest, pending)
            rec = client.run_turn(1, audio, input_text=item.get("transcript") or item.get("text") or "",
                                  delegate_reply=item.get("delegate_reply") or "Here is the result from Nexus.",
                                  timeout=self.args.timeout)
            self.record_row(suite_name, item, None, 1, rec, audio, meta)
        finally:
            client.close()

    def run_conversation(self, suite_name: str, item: dict) -> None:
        turns = item.get("conversation") or item.get("turns") or []
        client = connect_ready(self.address, proc=self.proc)
        try:
            for idx, turn in enumerate(turns, 1):
                t = dict(turn)
                t.setdefault("id", item.get("id"))
                digest, pending = item_status(t)
                client.set_status(digest, pending)
                audio, path, meta = synth_audio(t)
                self.note_meta(meta)
                rec = client.run_turn(
                    idx, audio,
                    input_text=t.get("transcript") or t.get("text") or "",
                    delegate_reply=t.get("delegate_reply") or item.get("delegate_reply") or "Here is the result from Nexus.",
                    timeout=self.args.timeout,
                )
                self.record_row(suite_name, item, turn, idx, rec, audio, meta)
        finally:
            client.close()

    def run_rapid(self, suite_name: str, item: dict) -> None:
        turns = item["turns"]
        audios = []
        metas = []
        for t in turns:
            t2 = dict(t); t2.setdefault("id", item.get("id"))
            a, _, m = synth_audio(t2)
            self.note_meta(m)
            audios.append(a); metas.append(m)
        client = connect_ready(self.address, proc=self.proc)
        try:
            client.set_status("", 0)
            t0 = time.perf_counter()
            client.send_turn(1, audios[0])
            time.sleep(0.35)
            client.send_turn(2, audios[1])
            time.sleep(0.35)
            client.send_turn(3, audios[2])
            send3 = time.perf_counter()
            final = TurnRecord(turn_id=3, input_text=turns[2].get("text", ""), rate=client.rate)
            cancelled_turns = []
            deadline = time.time() + 60
            while time.time() < deadline:
                msg = client._recv(0.05)
                if msg is None:
                    if final.done_text is not None or final.error is not None:
                        break
                    continue
                now = time.perf_counter()
                if isinstance(msg, bytes):
                    tid, = struct.unpack_from("<I", msg)
                    if tid == 3:
                        if final.first_audio_ms is None:
                            final.first_audio_ms = round((now - send3) * 1000.0, 1)
                        final.pcm.extend(msg[4:])
                    continue
                ev = json.loads(msg)
                tid = ev.get("turn")
                if ev.get("type") == "cancelled":
                    cancelled_turns.append(tid)
                if tid != 3:
                    continue
                et = ev.get("type")
                if et == "tool":
                    final.tools.append({"name": ev.get("name"), "text": ev.get("text")})
                elif et == "text":
                    final.text_events.append(ev.get("text", ""))
                elif et == "delegate":
                    final.delegate.append(ev.get("heard", ""))
                elif et == "done":
                    final.done_text = ev.get("text")
                    final.done_ms = round((now - send3) * 1000.0, 1)
                elif et == "error":
                    final.error = ev.get("text")
                    final.done_ms = round((now - send3) * 1000.0, 1)
                if final.done_text is not None or final.error is not None:
                    break
            final.total_ms = final.done_ms
            final.audio_duration_s = round(len(final.pcm) / 2 / max(client.rate, 1), 3)
            client.send_heard(3)
            self.record_row(suite_name, item, turns[2], 1, final, audios[2], metas[2],
                            extra={"rapid_turn_count": 3, "rapid_span_s": round(send3 - t0, 2),
                                   "cancelled_turns": cancelled_turns})
        finally:
            client.close()

    def run_disconnect(self, suite_name: str, item: dict) -> None:
        audio, _, meta = synth_audio(item)
        self.note_meta(meta)
        client = connect_ready(self.address, proc=self.proc)
        try:
            client.set_status("", 0)
            rec = client.run_turn(1, audio, input_text=item.get("text", ""), playback=False,
                                  disconnect_after_s=0.1, send_heard=False, timeout=30)
        finally:
            client.close()
        survives = False
        probe_error = None
        try:
            probe = connect_ready(self.address, proc=self.proc)
            try:
                probe.set_status("", 0)
                p_audio, _, _ = synth_audio({"id": "probe", "text": "Hi there."})
                p_rec = probe.run_turn(1, p_audio, input_text="Hi there.", timeout=30)
                survives = p_rec.done_text is not None and p_rec.error is None
                probe_error = p_rec.error
            finally:
                probe.close()
        except Exception as exc:
            probe_error = f"{type(exc).__name__}: {exc}"
        extra = {"disconnected_after_s": 0.1, "server_survived": survives}
        if not survives:
            extra["force_failures"] = ["server_did_not_survive"]
        self.record_row(suite_name, item, None, 1, rec, audio, meta, extra=extra)

    def run_soak(self, suite_name: str, item: dict) -> None:
        duration_s = float(item.get("duration_s", 30)) * 60.0
        client = connect_ready(self.address, proc=self.proc)
        t_start = time.time()
        latencies = []
        rss_samples = []
        turns = 0
        try:
            client.set_status("", 0)
            audio, _, meta = synth_audio({"id": "soak", "text": "Tell me a joke."})
            self.note_meta(meta)
            while time.time() - t_start < duration_s:
                rec = client.run_turn(turns + 1, audio, input_text="Tell me a joke.",
                                      delegate_reply="Here is the result from Nexus.", timeout=120)
                turns += 1
                if rec.first_audio_ms is not None:
                    latencies.append(rec.first_audio_ms)
                r = self.rss()
                if r is not None:
                    rss_samples.append(r)
        finally:
            client.close()
        growth = None
        if len(rss_samples) >= 2:
            growth = round(rss_samples[-1] - rss_samples[0], 1)
        row = {"suite": suite_name, "item_id": item.get("id"), "turn_index": 1,
               "expected": item.get("expected"), "route": "local", "input_text": item.get("text", ""),
               "spoken_text": "", "transcript": None, "retranscript": None,
               "first_audio_ms": None, "total_ms": None, "audio_duration_s": 0.0,
               "played_ms": None, "rss_mb": max(rss_samples) if rss_samples else self.rss(),
               "mlx_memory_mb": None, "error": None, "provenance": {},
               "checks": {"pass": True, "failures": [], "route": "local", "expected_route": "local",
                          "heard_wer": None, "spoken_audio_wer": None, "sentence_count": 0,
                          "banned_phrases": [], "duplicated": False, "repeated_sentences": [],
                          "repeated_ngrams": [], "markup": [], "key_facts": None, "judged": None},
               "soak_turns": turns, "soak_duration_s": round(time.time() - t_start, 1),
               "rss_growth_mb": growth, "latency_first_ms": latencies[0] if latencies else None,
               "latency_last_ms": latencies[-1] if latencies else None}
        self.rows.append(row)
        print(f"[{suite_name}/{item.get('id')}] soak turns={turns} rss_growth={growth}", flush=True)


def load_suite(name: str) -> dict:
    path = SUITES_DIR / SUITE_FILES[name]
    return json.loads(path.read_text())


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description="Manager voice evaluation runner (plan 86)")
    ap.add_argument("--mode", required=True, choices=["text", "audio2", "audio"])
    ap.add_argument("--suite", action="append", default=None,
                    help="suite name or 'all'; repeatable (default all)")
    ap.add_argument("--limit", type=int, default=0, help="limit items per suite (smoke runs)")
    ap.add_argument("--address", default=None, help="existing server address host:port; otherwise start our own")
    ap.add_argument("--port", type=int, default=0, help="port for the server we start (default: free port)")
    ap.add_argument("--barge", choices=["off", "trelis"], default="off")
    ap.add_argument("--delegate-timeout", type=float, default=5.0, help="LFM_DELEGATE_TIMEOUT for our server")
    ap.add_argument("--timeout", type=float, default=180.0, help="per-turn receive timeout seconds")
    ap.add_argument("--judge", default="none", help="pluggable judge hook (only 'none' implemented)")
    ap.add_argument("--include-soak", action="store_true", help="run the 30-minute soak item")
    ap.add_argument("--label", default="pre-fix baseline",
                    help="report label; default marks this branch as the pre-text-fix baseline")
    ap.add_argument("--date", default=date.today().isoformat())
    args = ap.parse_args(argv)

    if args.mode == "audio2":
        print(
            "error: --mode audio2 is not available yet: the server has no LFM_MODEL=audio2 pipeline "
            "(plan 86 step 3; LFM_MODEL accepts text, audio or omni). Re-run with --mode text or --mode audio.",
            file=sys.stderr,
        )
        return 2

    from .judge import get_judge
    judge = get_judge(args.judge)

    suites = args.suite or ["all"]
    chosen = []
    for s in suites:
        if s in ("12-interruptions", "interruptions", "12"):
            print("error: suite 12 (interruptions) data is out of scope for step 2; the client supports "
                  "barge frames and interrupt_with_turn for step 4.", file=sys.stderr)
            return 2
        if s == "all":
            chosen = list(SUITE_NAMES)
            break
        if s not in SUITE_NAMES:
            print(f"error: unknown suite {s!r}; choose from {', '.join(SUITE_NAMES)} or all", file=sys.stderr)
            return 2
        if s not in chosen:
            chosen.append(s)

    OUT.mkdir(parents=True, exist_ok=True)
    proc = None
    log_path = None
    if args.address:
        address = args.address
        server_desc = f"external at {address}"
    else:
        port = args.port or free_port()
        address = f"127.0.0.1:{port}"
        proc, log_path = start_server(args.mode, port, args)
        server_desc = f"own server on {address} (LFM_MODEL={args.mode}, LFM_TOOLS=manager, LFM_BARGE={args.barge}, pid {proc.pid}, log {log_path})"

    asr = CohereASR()
    runner = Runner(args, address, proc if not args.address else None, asr, judge)
    if args.address:
        # cannot sample an external process
        pass

    started = time.time()
    try:
        # Wait for readiness before starting the clock on the first item.
        probe = connect_ready(address, proc=proc if not args.address else None)
        probe.close()
        for s in chosen:
            suite = load_suite(s)
            items = suite.get("items", [])
            if args.limit and args.limit > 0:
                items = items[: args.limit]
            print(f"== suite {s} ({len(items)} items) ==", flush=True)
            for item in items:
                if item.get("conversation") is not None:
                    runner.run_conversation(f"{suite['number']:02d}-{s}", item)
                elif item.get("kind") == "rapid_turns":
                    runner.run_rapid(f"{suite['number']:02d}-{s}", item)
                else:
                    runner.run_single(f"{suite['number']:02d}-{s}", item)
    finally:
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
        if log_path is not None and not args.address:
            pass

    command = "uv run python -m evals.run " + " ".join(shlex.quote(a) for a in (argv if argv is not None else sys.argv[1:]))
    notes = [
        "Input speech synthesized with Phonon ptts using cached voices: phonon-31m-en default, "
        "phonon-13.3m-en default, phonon-13.3m-en Sterling (6MFfc37kq0sBjBjy), plus the approved "
        "downloaded catalogue voices Zoey, Juniper, Harper and Hadley when present in evals/out/voices/; "
        "normal speed, resampled to 16 kHz mono, cached in evals/out/inputs (gitignored).",
        "Recorded WAVs from lfm-voice/checks/wavs/ are used directly where the suite data names them.",
        "Every received turn is played on a client real-time playback clock; `heard` is sent after playback, "
        "and playback_stopped includes played_ms (current server ignores played_ms).",
        "Cohere re-transcription of returned audio uses " + COHERE_MODEL_ID + " rev " + COHERE_REVISION[:8] + " offline.",
        "MLX memory of the server process is not exposed cross-process; mlx_memory_mb is null and RSS of the "
        "server process tree is recorded per turn.",
    ]
    if asr.error:
        notes.append(f"Cohere ASR issue during run: {asr.error}")
    notes.extend(synth.voice_notes())
    if "pre-fix" in (args.label or "").lower():
        notes.append(
            "Pre-fix baseline: lfm-voice/lfm_voice/* is unchanged on branch lfm-voice-evals; "
            "the concurrent text-pipeline fixes on branch lfm-text-pipeline change spoken output."
        )
    if args.mode == "audio":
        notes.append("Audio mode uses LFM_MODEL=audio (LFM3-Audio 2B MLX); tone suite may gain from it.")
    results = {
        "meta": {
            "mode": args.mode,
            "label": args.label,
            "date": args.date,
            "timestamp": datetime.now().isoformat(timespec="seconds"),
            "command": command,
            "suites": chosen,
            "address": address,
            "server": server_desc,
            "peak_rss_mb": runner.peak_rss,
            "mlx_memory_note": "not available cross-process (null); RSS recorded",
            "judge_note": json.dumps(judge.describe(), ensure_ascii=False),
            "voices_used": sorted(runner.voices_used),
            "recorded_wavs_used": sorted(runner.wavs_used),
            "cohere_model": COHERE_MODEL_ID,
            "cohere_revision": COHERE_REVISION,
            "asr_error": asr.error,
            "elapsed_s": round(time.time() - started, 1),
            "notes": notes,
        },
        "rows": runner.rows,
    }
    out_json = OUT / f"results-{args.date}-{args.mode}.json"
    out_json.write_text(json.dumps(results, indent=2))
    report_path = report.write_report(args.date, args.mode, results)
    print(f"WROTE {out_json}")
    print(f"REPORT {report_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
