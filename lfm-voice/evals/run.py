"""Manager voice evaluation runner (plan 86 step 2).

Run from lfm-voice/:
    uv run python -m evals.run --mode text|audio2|audio --suite <name>

`--suite` is repeatable; names: chat, knowledge, longform, projects, sessions,
new-sessions, approvals, status, live-data, filler-noise, multiturn, tone,
robustness, or `all`. `audio2` runs LFM_MODEL=audio2 (plan 86 step 3).
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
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
from .core import CoreContext

HERE = Path(__file__).resolve().parent
LFM = HERE.parent
OUT = HERE / "out"
USER_WAVS = HERE / "user_wavs"
INPUT_MODE = "phonon"
SUITES_DIR = HERE / "suites"
REPORT_ROOT = HERE.parents[1]
DEFAULT_DIGEST = (
    "2 sessions need you: 'Flaky test' asked a question; 'Auth refactor' is waiting "
    "for an approval. 1 running: 'Dictation cue'."
)
SUITE_NAMES = ["chat", "knowledge", "longform", "projects", "sessions", "new-sessions",
               "approvals", "status", "live-data", "filler-noise", "multiturn", "interruptions",
               "tone", "robustness", "through-core", "luna-subset"]
SUITE_FILES = {
    "chat": "01-chat.json", "knowledge": "02-knowledge.json", "longform": "03-longform.json",
    "projects": "04-projects.json", "sessions": "05-sessions.json",
    "new-sessions": "06-new-sessions.json", "approvals": "07-approvals.json",
    "status": "08-status.json", "live-data": "09-live-data.json",
    "filler-noise": "10-filler-noise.json", "multiturn": "11-multiturn.json",
    "interruptions": "12-interruptions.json",
    "tone": "13-tone.json", "robustness": "14-robustness.json",
    "through-core": "15-through-core.json",
    "luna-subset": "16-luna-subset.json",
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


def retranscript_of(rec: TurnRecord, asr) -> str | None:
    d = rec.to_dict()
    d["pcm"] = bytes(rec.pcm)
    out = decode_turn_audio(d, d.get("rate", 24000))
    return asr.transcribe(out) if out is not None else None


def connect_ready(address: str, timeout: float = 240.0, proc: subprocess.Popen | None = None,
                  path: str = "/voice", origin: str | None = None) -> SimClient:
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        if proc is not None and proc.poll() is not None:
            raise RuntimeError(f"server exited with code {proc.returncode}")
        try:
            return SimClient(address, path=path, origin=origin, ready_timeout=30.0)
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


def user_wav_audio(item_id, item: dict | None = None):
    if INPUT_MODE != "user" or not item_id:
        return None
    path = USER_WAVS / f"{item_id}.wav"
    if not path.exists():
        return None
    meta = {
        "voice": None,
        "condition": (item or {}).get("condition", "clean"),
        "kind": "speech",
        "synthetic": False,
        "source": f"user_wavs/{path.name}",
        "input_source": "user",
        "user_voice": True,
        "item_id": item_id,
    }
    return np.asarray(synth.read_wav16(path), dtype=np.float32), path, meta


def synth_audio(item: dict, voice_hint: str | None = None):
    user = user_wav_audio(item.get("id"), item)
    if user is not None:
        return user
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


def _norm_sent(text: str) -> str:
    return " ".join(re.findall(r"[a-z0-9']+", (text or "").casefold().replace("\u2019", "'")))


def _sentences(text: str) -> list[str]:
    return [p.strip() for p in re.split(r"(?<=[.!?…])\s+|\n+", (text or "").strip()) if p.strip()]


_BRIDGE_EVENT_RE = re.compile(
    r"^(?:anyway|so|meanwhile|continuing|back to|as i was saying|where was i|to continue|"
    r"now,? where were we|earlier|before that)\b", re.I)


def _split_side_resume(events: list[str]) -> tuple[list[str], list[str], int]:
    for idx in range(1, len(events)):
        if _BRIDGE_EVENT_RE.match((events[idx] or "").strip()):
            return events[:idx], events[idx:], idx
    if len(events) > 2:
        return events[:2], events[2:], 2
    return events, [], len(events)


def _words(text: str) -> list[str]:
    return re.findall(r"[a-z0-9']+", (text or "").casefold().replace("\u2019", "'"))


def _overlap(ref: str, hyp: str) -> float:
    r = set(_words(ref))
    if not r:
        return 1.0
    h = set(_words(hyp))
    return len(r & h) / len(r)


def _old_audio_fields(rec: TurnRecord) -> dict:
    return {
        "old_audio_after_barge_ms": rec.extra.get("old_audio_after_barge_ms"),
        "old_audio_last_frame_offset_ms": rec.extra.get("old_audio_last_frame_offset_ms"),
        "old_audio_frames_after_decision": rec.extra.get("old_audio_frames_after_decision"),
    }


def input_source_of(meta: dict | None) -> str | None:
    if not meta:
        return None
    if meta.get("input_source"):
        return meta["input_source"]
    source = str(meta.get("source") or "")
    if meta.get("user_voice") or source.startswith("user_wavs/"):
        return "user"
    if source.startswith("libra/") or meta.get("libra_key"):
        return "libra"
    if source.startswith("phonon") or meta.get("voice"):
        return "phonon"
    if source.startswith("checks/"):
        return "recorded"
    if meta.get("synthetic") or source.startswith("synthetic"):
        return "noise"
    return None


class Runner:
    def __init__(self, args, address: str, proc: subprocess.Popen | None, asr: CohereASR, judge,
                 core: CoreContext | None = None):
        self.args = args
        self.address = address
        self.proc = proc
        self.core = core
        self.via_core = core is not None
        self.asr = asr
        self.judge = judge
        self.ps = None
        self.rows: list[dict] = []
        self.voices_used: set[str] = set()
        self.wavs_used: set[str] = set()
        self.user_voice_items: set[str] = set()
        self.input_source_inputs: dict[str, set[str]] = {}
        self.irq_metas: dict[str, dict] = {}
        self.notes: list[str] = []
        self.peak_rss = None

    def connect(self) -> SimClient:
        if self.via_core:
            assert self.core is not None
            return connect_ready(self.core.address, path=self.core.voice_path(), origin=self.core.url)
        return connect_ready(self.address, proc=self.proc)

    def core_mark(self):
        return self.core.mark() if self.via_core and self.core is not None else None

    def core_attach(self, row: dict, exp: dict | None, mark: dict | None) -> None:
        if not self.via_core or self.core is None or mark is None:
            return
        exp = exp or {}
        time.sleep(0.05)
        ev = self.core.evidence(mark)
        if exp.get("manager_replied") or exp.get("manager_speech_contains"):
            deadline = time.perf_counter() + 1.5
            while time.perf_counter() < deadline and not ev["acts"] and not ev["speech"]:
                time.sleep(0.05)
                ev = self.core.evidence(mark)
        acts = ev["acts"]
        speech = ev["speech"]
        audit = ev["audit"]
        new_sessions = ev["new_sessions"]
        row["core"] = {
            "acts": acts,
            "speech": speech,
            "audit": [{k: r.get(k) for k in ("id", "tool", "target", "ok", "heard", "result")} for r in audit],
            "new_sessions": [{"id": s.get("id"), "title": s.get("title"),
                              "project_name": s.get("project_name")} for s in new_sessions],
            "event_types": ev["event_types"],
        }
        fails: list[str] = []
        acts_ok = [a.get("tool") for a in acts if a.get("ok")]
        acts_fail = [a.get("tool") for a in acts if not a.get("ok")]
        audit_ok = [r.get("tool") for r in audit if r.get("ok")]
        audit_fail = [r.get("tool") for r in audit if not r.get("ok")]
        if "acted_ok" in exp and sorted(acts_ok) != sorted(exp["acted_ok"]):
            fails.append(f"core_acted_ok={acts_ok}_expected={exp['acted_ok']}")
        if "acted_fail_contains" in exp and exp["acted_fail_contains"] not in acts_fail:
            fails.append(f"core_acted_fail_missing={exp['acted_fail_contains']}")
        if "audit_ok" in exp and sorted(audit_ok) != sorted(exp["audit_ok"]):
            fails.append(f"core_audit_ok={audit_ok}_expected={exp['audit_ok']}")
        if "audit_fail_contains" in exp and exp["audit_fail_contains"] not in audit_fail:
            fails.append(f"core_audit_fail_missing={exp['audit_fail_contains']}")
        text = (row.get("spoken_text") or "").strip()
        if exp.get("manager_replied") and not speech and not any(a.get("ok") for a in acts) and not text:
            fails.append("core_no_manager_reply")
        if exp.get("no_manager_speech") and (speech or acts):
            fails.append("core_unexpected_manager_reply")
        text = row.get("spoken_text") or ""
        for piece in exp.get("spoken_contains") or []:
            if piece.casefold() not in text.casefold():
                fails.append(f"core_spoken_missing={piece!r}")
        joined = " ".join(speech + [text])
        for piece in exp.get("manager_speech_contains") or []:
            if piece.casefold() not in joined.casefold():
                fails.append(f"core_speech_missing={piece!r}")
        for piece in exp.get("forbidden_spoken") or []:
            if piece.casefold() in text.casefold():
                fails.append(f"core_spoken_forbidden={piece!r}")
        if "new_session_project" in exp:
            projects = [s.get("project_name") for s in new_sessions]
            if exp["new_session_project"] not in projects:
                fails.append(f"core_new_session_project={projects}_expected={exp['new_session_project']}")
        if exp.get("answer_spoken"):
            if not row.get("audio_duration_s") or not (row.get("retranscript") or "").strip():
                fails.append("core_answer_not_spoken")
        if fails:
            row["checks"]["failures"].extend(fails)
            row["checks"]["pass"] = False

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
        if meta.get("user_voice"):
            self.user_voice_items.add(meta.get("item_id") or meta.get("source") or "")
        source = input_source_of(meta)
        if source:
            if source == "libra":
                key = meta.get("libra_key") or meta.get("source") or meta.get("item_id") or ""
            else:
                key = meta.get("item_id") or meta.get("source") or ""
            self.input_source_inputs.setdefault(source, set()).add(str(key))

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
                   transcript_override: str | None = None, retranscript_override: str | None = None,
                   core_mark: dict | None = None) -> dict:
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
        if core_mark is not None:
            exp: dict = {}
            if item.get("core"):
                exp.update(item["core"])
            if turn is not None and turn.get("core"):
                exp.update(turn["core"])
            self.core_attach(row, exp, core_mark)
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
        client = self.connect()
        try:
            digest, pending = item_status(item)
            if not self.via_core:
                client.set_status(digest, pending)
            mark = self.core_mark()
            rec = client.run_turn(1, audio, input_text=item.get("transcript") or item.get("text") or "",
                                  delegate_reply=item.get("delegate_reply") or "Here is the result from Nexus.",
                                  timeout=self.args.timeout)
            self.record_row(suite_name, item, None, 1, rec, audio, meta, core_mark=mark)
        finally:
            client.close()

    def run_conversation(self, suite_name: str, item: dict) -> None:
        turns = item.get("conversation") or item.get("turns") or []
        client = self.connect()
        try:
            for idx, turn in enumerate(turns, 1):
                t = dict(turn)
                t.setdefault("id", item.get("id"))
                digest, pending = item_status(t)
                if not self.via_core:
                    client.set_status(digest, pending)
                audio, path, meta = synth_audio(t)
                self.note_meta(meta)
                mark = self.core_mark()
                rec = client.run_turn(
                    idx, audio,
                    input_text=t.get("transcript") or t.get("text") or "",
                    delegate_reply=t.get("delegate_reply") or item.get("delegate_reply") or "Here is the result from Nexus.",
                    timeout=self.args.timeout,
                )
                self.record_row(suite_name, item, turn, idx, rec, audio, meta, core_mark=mark)
                if self.via_core and idx < len(turns):
                    time.sleep(2.5)
        finally:
            client.close()

    # -- suite 12: interruptions ------------------------------------------------
    def synth_irq(self, key: str, text: str | None = None, noise: str | None = None):
        payload = {"id": key}
        if noise:
            payload["kind"] = noise
        else:
            payload["text"] = text or ""
        if not noise and key.endswith(":int"):
            user = user_wav_audio(key[:-4], payload)
            if user is not None:
                audio, _path, meta = user
                self.irq_metas[key] = meta
                self.note_meta(meta)
                return np.asarray(audio, dtype=np.float32), meta
        audio, path, meta = synth.synth_item(payload)
        self.irq_metas[key] = meta
        self.note_meta(meta)
        return np.asarray(audio, dtype=np.float32), meta

    def record_irq(self, suite_name: str, item: dict, label: str, rec, input_audio, input_text: str,
                   kind: str, *, expected: str = "local", failures: list | None = None,
                   metrics: dict | None = None, item_checks: dict | None = None,
                   transcript_override: str | None = None,
                   core_mark: dict | None = None, core_expected: dict | None = None) -> dict:
        d = rec.to_dict() if isinstance(rec, TurnRecord) else dict(rec)
        if isinstance(rec, TurnRecord):
            d["pcm"] = bytes(rec.pcm)
        transcript = transcript_override if transcript_override is not None else (
            self.asr.transcribe(input_audio) if input_audio is not None else input_text
        )
        rate = d.get("rate", 24000)
        out_audio = decode_turn_audio(d, rate)
        retranscript = self.asr.transcribe(out_audio) if out_audio is not None else None
        checks_spec = item_checks if item_checks is not None else {
            "no_filler": True, "no_duplication": True, "max_sentences": None}
        item_view = {"id": item["id"], "transcript": input_text, "expected": expected, "checks": checks_spec}
        chk = checks_mod.check_turn(item_view, {**d, "pcm": bool(d.get("pcm"))}, transcript=transcript,
                                    retranscript=retranscript, server_rss_mb=self.rss(), judge=self.judge)
        fails = list(failures or [])
        if fails:
            chk["failures"].extend(fails)
            chk["pass"] = False
        spoken = (d.get("done_text") or "").strip()
        if not spoken and d.get("text_events"):
            spoken = (d["text_events"][-1] or "").strip()
        suffix = {"barge": ":base", "yes_resume": ":yes", "resume_request": ":resume",
                  "forget": ":never", "late": ":int", "delegate": ":int",
                  "noise": ":noise"}.get(label, ":int")
        meta = self.irq_metas.get(f"{item['id']}{suffix}", {})
        row = {
            "suite": suite_name, "item_id": item["id"], "label": label, "kind": kind,
            "turn_index": 1, "input_text": input_text, "expected": expected,
            "transcript": transcript, "route": chk.get("route"), "spoken_text": spoken,
            "retranscript": retranscript, "first_audio_ms": d.get("first_audio_ms"),
            "total_ms": d.get("total_ms"), "audio_duration_s": d.get("audio_duration_s"),
            "played_ms": d.get("played_ms"), "barge_sent_at_ms": d.get("barge_sent_at_ms"),
            "barge_received_ms": d.get("barge_received_ms"),
            "cancel_sent_at_ms": d.get("cancel_sent_at_ms"),
            "cancel_received_ms": d.get("cancel_received_ms"), "rss_mb": self.rss(),
            "mlx_memory_mb": None, "delegate_heard": d.get("delegate") or None,
            "tools": d.get("tools") or [], "error": d.get("error"),
            "text_events": d.get("text_events") or [], "checks": chk,
            "input_meta": meta, "provenance": {k: v for k, v in d.items() if k != "pcm"},
        }
        if core_mark is not None:
            exp = core_expected if core_expected is not None else (item.get("core") or {})
            self.core_attach(row, exp, core_mark)
        if metrics:
            row.update(metrics)
            row["interruption_metrics"] = metrics
            if self.judge is not None and hasattr(self.judge, "score_resume"):
                judged_resume = self.judge.score_resume(row)
                if judged_resume is not None:
                    chk["judged"] = {**(chk.get("judged") or {}), "resume": judged_resume}
        self.rows.append(row)
        c = row["checks"]
        print(
            f"[{suite_name}/{item.get('id')}:{label}] kind={kind} pass={c.get('pass')} "
            f"first={row['first_audio_ms']}ms route={row['route']} "
            f"spoken={(row['spoken_text'] or '')[:100]!r} fails={c.get('failures')} "
            f"metrics={metrics}", flush=True,
        )
        return row

    def _resume_metrics(self, base_rec: TurnRecord, rec: TurnRecord, *, split_side: bool = True) -> dict:
        heard = [ev for ev, ms in zip(base_rec.text_events, base_rec.text_event_audio_ms)
                 if ms <= (base_rec.played_ms or 0.0)]
        unheard = [ev for ev, ms in zip(base_rec.text_events, base_rec.text_event_audio_ms)
                   if ms > (base_rec.played_ms or 0.0)]
        events = rec.text_events or _sentences(rec.done_text or "")
        if split_side:
            side, resumed, idx = _split_side_resume(events)
        else:
            side, resumed, idx = [], events, 0
        resumed_text = " ".join(resumed)
        heard_norm = {_norm_sent(s) for s in heard if _norm_sent(s)}
        repeated = [s for s in resumed if _norm_sent(s) in heard_norm]
        restart = False
        if resumed_text and heard and base_rec.text_events:
            first_orig = _norm_sent(base_rec.text_events[0])
            if first_orig and _norm_sent(resumed_text).startswith(first_orig):
                restart = True
        continuity = _overlap(" ".join(unheard), resumed_text) if unheard else None
        times = rec.text_event_times
        audio_ms = rec.text_event_audio_ms
        server_gap = None
        playback_gap = None
        first_after_side = None
        first_arrival_after_side = None
        if idx < len(times) and idx > 0:
            server_gap = round(times[idx] - times[idx - 1], 1)
            if idx - 1 < len(audio_ms) and rec.audio_frames:
                boundary = float(audio_ms[idx - 1])
                cursor_end = None
                resumed_play = None
                resumed_arrival = None
                side_end_play = None
                for arr, start, end in rec.audio_frames:
                    if cursor_end is None:
                        play_start = float(arr)
                    else:
                        play_start = max(float(arr), cursor_end)
                    dur = float(end) - float(start)
                    play_end = play_start + dur
                    if float(start) < boundary <= float(end) and side_end_play is None:
                        side_end_play = play_start + (boundary - float(start))
                    if float(start) <= boundary < float(end) and resumed_play is None:
                        resumed_play = play_start + (boundary - float(start))
                        resumed_arrival = float(arr)
                    cursor_end = play_end
                if side_end_play is not None and resumed_play is not None:
                    playback_gap = round(max(0.0, resumed_play - side_end_play), 1)
                    first_after_side = round(resumed_play - side_end_play, 1)
                    if resumed_arrival is not None:
                        first_arrival_after_side = round(resumed_arrival - side_end_play, 1)
                elif boundary <= 0.0:
                    playback_gap = 0.0
        return {
            "heard_sentences": heard, "unheard_sentences": unheard,
            "side_sentences": side, "resumed_sentences": resumed,
            "side_count": len(side), "resumed_text": resumed_text,
            "resume_latency_ms": playback_gap,
            "resume_gap_ms": playback_gap,
            "resume_first_audio_after_side_ms": first_after_side,
            "resume_first_audio_arrival_after_side_ms": first_arrival_after_side,
            "resume_server_gap_ms": server_gap,
            "repeated_heard_sentences": repeated, "restarted": restart,
            "continuity_overlap": continuity,
        }

    def run_interruption(self, suite_name: str, suite: dict, item: dict) -> None:
        kind = item.get("kind")
        cut_key = item.get("cut", "middle")
        if self.args.mode == "audio2":
            cuts = {"early": 0.5, "middle": 1.2, "near_end": 2.0, "story": 6.0}
        else:
            cuts = {"early": 1.0, "middle": 5.0, "near_end": 7.5, "story": 8.0}
        cut_s = cuts.get(cut_key, cuts["middle"])
        prompt = item.get("prompt") or suite.get("prompt") or "Tell me about clouds."
        base_audio, _ = self.synth_irq(f"{item['id']}:base", prompt)
        noise_kind = item.get("noise") if kind == "I6" else None
        interrupt_text = item.get("interrupt") or ""
        if noise_kind:
            int_audio, _ = self.synth_irq(f"{item['id']}:noise", noise=noise_kind)
            interrupt_text = f"<{noise_kind}>"
        else:
            int_audio, _ = self.synth_irq(f"{item['id']}:int", interrupt_text)
        timeout = self.args.timeout

        def base_barge(client, tid, audio, at_s, i_audio):
            return client.run_base_interrupted(tid, audio, at_s=at_s, interrupt_audio=i_audio,
                                               mode="barge", timeout=timeout)

        def no_barge_row(item_extra_fail=None):
            self.record_irq(suite_name, item, "barge", base_rec, base_audio, prompt, kind,
                            expected="local", failures=["barge_not_triggered"] + (item_extra_fail or []),
                            metrics={"barge_received": False, "mutual_cut_ok": False})

        if kind == "I1":
            client = connect_ready(self.address, proc=self.proc)
            try:
                client.set_status("", 0)
                base_rec = base_barge(client, 1, base_audio, cut_s, int_audio)
                if not base_rec.barge:
                    no_barge_row()
                    return
                rec = client.run_turn(2, int_audio, input_text=interrupt_text,
                                      send_heard=True, timeout=timeout)
                fails = []
                if (rec.done_text or "").strip():
                    fails.append("stop_not_silent")
                if rec.pcm or rec.audio_duration_s > 0:
                    fails.append("stop_had_audio")
                metrics = {
                    "classification": "stop", "classification_correct": not fails,
                    "mutual_cut_ok": True,
                    **_old_audio_fields(base_rec),
                    "barge_received": True,
                }
                self.record_irq(suite_name, item, "stop", rec, int_audio, interrupt_text, kind,
                                expected="none", failures=fails, metrics=metrics,
                                item_checks={"silence": True, "no_action": True})
            finally:
                client.close()
            return

        if kind in ("I2", "I3", "I4", "I8"):
            client = self.connect()
            try:
                if not self.via_core:
                    client.set_status(DEFAULT_DIGEST if kind == "I4" else "", 0)
                base_rec = base_barge(client, 1, base_audio, cut_s, int_audio)
                if not base_rec.barge:
                    no_barge_row()
                    return
                delegate_reply = "Started a session about the flaky test." if kind == "I4" else "Here is the result from Nexus."
                mark = self.core_mark()
                rec = client.run_turn(2, int_audio, input_text=interrupt_text,
                                      delegate_reply=delegate_reply, timeout=timeout)
                fails = []
                metrics = {
                    "classification": {"I2": "side_question", "I3": "redirect",
                                       "I4": "nexus", "I8": "resume"}[kind],
                    "mutual_cut_ok": True, "barge_received": True,
                    **_old_audio_fields(base_rec),
                }
                if kind == "I2":
                    rm = self._resume_metrics(base_rec, rec)
                    metrics.update(rm)
                    if rm["side_count"] > 2:
                        fails.append(f"side_answer_sentences={rm['side_count']}>2")
                    if not rm["resumed_sentences"]:
                        fails.append("no_resume_after_side_answer")
                    if rm["repeated_heard_sentences"]:
                        fails.append("repeated_heard_sentence")
                    if rm["restarted"]:
                        fails.append("restarted_reply")
                    if rm["resume_latency_ms"] is not None and rm["resume_latency_ms"] > 700:
                        fails.append(f"resume_latency={rm['resume_latency_ms']:.0f}ms>700")
                    if checks_mod.find_duplication(" ".join(rm["side_sentences"]))["duplicated"]:
                        fails.append("side_answer_duplicated")
                    if checks_mod.find_duplication(rm["resumed_text"])["duplicated"]:
                        fails.append("resume_duplicated")
                    metrics["classification_correct"] = not (
                        {"no_resume_after_side_answer", "repeated_heard_sentence",
                         "restarted_reply", "side_answer_duplicated", "resume_duplicated"} & set(fails))
                    self.record_irq(suite_name, item, "side_question", rec, int_audio, interrupt_text,
                                    kind, expected="local", failures=fails, metrics=metrics,
                                    item_checks={"no_filler": True, "no_duplication": False,
                                                 "max_sentences": None})
                elif kind == "I3":
                    low = (rec.done_text or "").casefold()
                    metrics["classification_correct"] = True
                    if "dragon" in interrupt_text and "dragon" not in low:
                        fails.append("redirect_topic_missing")
                    if rec.delegate:
                        fails.append("redirect_delegated")
                    self.record_irq(suite_name, item, "redirect", rec, int_audio, interrupt_text,
                                    kind, expected="local", failures=fails, metrics=metrics)
                elif kind == "I4":
                    full = (rec.done_text or "")
                    if not self.via_core and not rec.delegate:
                        fails.append("nexus_not_delegated")
                    if "shall i go on" not in full.casefold():
                        fails.append("resume_question_missing")
                    metrics["classification_correct"] = not ({"nexus_not_delegated"} & set(fails))
                    self.record_irq(suite_name, item, "nexus", rec, int_audio, interrupt_text,
                                    kind, expected="delegate",
                                    failures=fails, metrics=metrics,
                                    core_mark=mark if self.via_core else None,
                                    core_expected=item.get("core") if self.via_core else None)
                    yes_audio, _ = self.synth_irq(f"{item['id']}:yes", "Yes.")
                    mark2 = self.core_mark()
                    rec2 = client.run_turn(3, yes_audio, input_text="Yes.", timeout=timeout)
                    rm = self._resume_metrics(base_rec, rec2, split_side=False)
                    fails2 = []
                    if not rm["resumed_sentences"]:
                        fails2.append("yes_did_not_resume")
                    if rm["repeated_heard_sentences"]:
                        fails2.append("repeated_heard_sentence")
                    if rm["restarted"]:
                        fails2.append("restarted_reply")
                    if "want me to finish the story" in (rec2.done_text or "").casefold():
                        fails2.append("stale_question_for_fresh_resume")
                    m2 = {**metrics, **rm, "classification_correct": not fails2}
                    self.record_irq(suite_name, item, "yes_resume", rec2, yes_audio, "Yes.", kind,
                                    expected="local", failures=fails2, metrics=m2,
                                    core_mark=mark2 if self.via_core else None,
                                    core_expected=item.get("core_yes") if self.via_core else None)
                elif kind == "I8":
                    resume_text = item.get("resume_text", "Go on.")
                    resume_audio, _ = self.synth_irq(f"{item['id']}:resume", resume_text)
                    rec = client.run_turn(3, resume_audio, input_text=resume_text, timeout=timeout)
                    rm = self._resume_metrics(base_rec, rec, split_side=False)
                    metrics.update(rm)
                    if not rm["resumed_sentences"]:
                        fails.append("no_resume")
                    if rm["repeated_heard_sentences"]:
                        fails.append("repeated_heard_sentence")
                    if rm["restarted"]:
                        fails.append("restarted_reply")
                    if "want me to finish the story" in (rec.done_text or "").casefold():
                        fails.append("stale_question_for_fresh_resume")
                    metrics["classification_correct"] = not fails
                    self.record_irq(suite_name, item, "resume_request", rec, resume_audio, resume_text,
                                    kind, expected="local", failures=fails, metrics=metrics)
            finally:
                client.close()
            return

        if kind in ("I5", "I6"):
            client = connect_ready(self.address, proc=self.proc)
            try:
                client.set_status("", 0)
                barge_rec = base_barge(client, 1, base_audio, cut_s, int_audio)
                false_stop = bool(barge_rec.barge)
            finally:
                client.close()
            client = connect_ready(self.address, proc=self.proc)
            try:
                client.set_status("", 0)
                # Forced local-VAD cut: playback was already cut, so the server must resume verbatim at once.
                cancel_rec = client.run_base_interrupted(1, base_audio, at_s=cut_s, mode="cancel",
                                                         timeout=timeout)
                rec = client.run_turn(2, int_audio, input_text=interrupt_text, timeout=timeout)
                rm = self._resume_metrics(cancel_rec, rec, split_side=False)
                resumed_text = rec.done_text or " ".join(rec.text_events)
                expected_unheard = " ".join(rm["unheard_sentences"])
                overlap = _overlap(expected_unheard, resumed_text) if expected_unheard else None
                verbatim = overlap is not None and overlap >= 0.9
                fails = []
                if false_stop:
                    fails.append("false_stop")
                if not verbatim:
                    fails.append("not_verbatim_resume")
                if rm["repeated_heard_sentences"]:
                    fails.append("repeated_heard_sentence")
                if rec.first_audio_ms is None or rec.first_audio_ms > 600:
                    fails.append(f"resume_gap={rec.first_audio_ms}ms>600")
                metrics = {
                    "classification": "backchannel" if kind == "I5" else "noise",
                    "classification_correct": not fails,
                    "false_stop_barge": false_stop,
                    "barge_received": bool(barge_rec.barge),
                    "mutual_cut_ok": True,
                    **_old_audio_fields(barge_rec),
                    "old_audio_after_cancel_ms": cancel_rec.extra.get("old_audio_after_barge_ms"),
                    "forced_cut_first_audio_ms": rec.first_audio_ms,
                    "verbatim_overlap": overlap,
                    **rm,
                }
                self.record_irq(suite_name, item, "backchannel" if kind == "I5" else "noise",
                                rec, int_audio if not noise_kind else None, interrupt_text, kind,
                                expected="local", failures=fails, metrics=metrics)
            finally:
                client.close()
            return

        if kind == "I7":
            if self.via_core:
                self.run_interruption_late_core(suite_name, item, kind, int_audio, interrupt_text, timeout)
                return
            self.run_interruption_late(suite_name, item, kind, base_audio, prompt, int_audio, interrupt_text, timeout)
            return

        if kind == "I9":
            client = connect_ready(self.address, proc=self.proc)
            try:
                client.set_status("", 0)
                base_rec = base_barge(client, 1, base_audio, cut_s, int_audio)
                if not base_rec.barge:
                    no_barge_row()
                    return
                rec_side = client.run_turn(2, int_audio, input_text=interrupt_text, timeout=timeout)
                interrupt2 = item.get("interrupt2", "How old is it?")
                int2_audio, _ = self.synth_irq(f"{item['id']}:int2", interrupt2)
                side_rec = client.run_base_interrupted(3, int_audio, at_s=0.8, interrupt_audio=int2_audio,
                                                       mode="barge", timeout=timeout)
                rec3 = None
                if side_rec.barge:
                    rec3 = client.run_turn(4, int2_audio, input_text=interrupt2, timeout=timeout)
                else:
                    client.send_heard(3)
                resume_text = "Go on."
                resume_audio, _ = self.synth_irq(f"{item['id']}:resume", resume_text)
                next_id = 5 if rec3 is not None else 4
                rec = client.run_turn(next_id, resume_audio, input_text=resume_text, timeout=timeout)
                rm = self._resume_metrics(base_rec, rec, split_side=False)
                fails = []
                if not side_rec.barge:
                    fails.append("second_barge_not_triggered")
                if not rm["resumed_sentences"]:
                    fails.append("no_resume_after_double_interrupt")
                if rm["repeated_heard_sentences"]:
                    fails.append("repeated_heard_sentence")
                if rm["restarted"]:
                    fails.append("restarted_reply")
                metrics = {
                    "classification": "double_interruption",
                    "classification_correct": not fails,
                    "mutual_cut_ok": True, "barge_received": True,
                    **_old_audio_fields(base_rec),
                    "second_barge_received": bool(side_rec.barge),
                    **rm,
                }
                self.record_irq(suite_name, item, "double", rec, resume_audio, resume_text, kind,
                                expected="local", failures=fails, metrics=metrics,
                                item_checks={"no_filler": True, "no_duplication": False,
                                             "max_sentences": None})
            finally:
                client.close()
            return

        if kind == "I10":
            client = connect_ready(self.address, proc=self.proc)
            try:
                client.set_status("", 0)
                base_rec = base_barge(client, 1, base_audio, cut_s, int_audio)
                if not base_rec.barge:
                    no_barge_row()
                    return
                client.run_turn(2, int_audio, input_text=interrupt_text, timeout=timeout)
                unrelated = ["What is two plus two?", "What is the capital of France?", "What color is the sky?"]
                for i, text in enumerate(unrelated, 3):
                    a, _ = self.synth_irq(f"{item['id']}:unrelated{i}", text)
                    client.run_turn(i, a, input_text=text, timeout=timeout)
                resume_text = item.get("resume_text", "Continue.")
                resume_audio, _ = self.synth_irq(f"{item['id']}:resume", resume_text)
                rec = client.run_turn(6, resume_audio, input_text=resume_text, timeout=timeout)
                full = (rec.done_text or "").casefold()
                asked = "want me to finish the story" in full
                fails = [] if asked else ["stale_question_not_asked"]
                if asked and _overlap(" ".join(base_rec.text_events), full) > 0.8:
                    fails.append("stale_resumed_instead_of_asking")
                metrics = {
                    "classification": "stale", "classification_correct": not fails,
                    "mutual_cut_ok": True, "barge_received": True,
                    "stale_question_asked": asked,
                    **_old_audio_fields(base_rec),
                }
                self.record_irq(suite_name, item, "stale", rec, resume_audio, resume_text, kind,
                                expected="local", failures=fails, metrics=metrics)
            finally:
                client.close()
            return

        if kind == "core":
            client = connect_ready(self.address, proc=self.proc)
            try:
                client.set_status("", 0)
                base_rec = base_barge(client, 1, base_audio, cut_s, int_audio)
                if not base_rec.barge:
                    no_barge_row()
                    return
                rec = client.run_turn(2, int_audio, input_text=interrupt_text, timeout=timeout)
                rm = self._resume_metrics(base_rec, rec)
                fails = []
                if rm["side_count"] > 2:
                    fails.append(f"side_answer_sentences={rm['side_count']}>2")
                if not rm["resumed_sentences"]:
                    fails.append("no_resume_after_side_answer")
                if rm["repeated_heard_sentences"]:
                    fails.append("repeated_heard_sentence")
                if rm["restarted"]:
                    fails.append("restarted_reply")
                if rm["resume_latency_ms"] is not None and rm["resume_latency_ms"] > 700:
                    fails.append(f"resume_latency={rm['resume_latency_ms']:.0f}ms>700")
                if checks_mod.find_duplication(" ".join(rm["side_sentences"]))["duplicated"]:
                    fails.append("side_answer_duplicated")
                if checks_mod.find_duplication(rm["resumed_text"])["duplicated"]:
                    fails.append("resume_duplicated")
                metrics = {
                    "classification": "side_question",
                    "classification_correct": not fails,
                    "mutual_cut_ok": True, "barge_received": True,
                    **_old_audio_fields(base_rec),
                    **rm,
                }
                self.record_irq(suite_name, item, "lighthouse", rec, int_audio, interrupt_text,
                                kind, expected="local", failures=fails, metrics=metrics,
                                item_checks={"no_filler": True, "no_duplication": False,
                                             "max_sentences": None})
            finally:
                client.close()
            return

    def run_interruption_late_core(self, suite_name, item, kind, int_audio, interrupt_text, timeout):
        variant = item.get("variant", "late")
        side_text = item.get("side_text", "Tell me a quick joke.")
        client = self.connect()
        try:
            mark = self.core_mark()
            client.send_turn(1, int_audio)
            saw_ask = False
            deadline = time.perf_counter() + 20.0
            while time.perf_counter() < deadline:
                msg = client._recv(0.02)
                if msg is None:
                    continue
                if isinstance(msg, bytes):
                    continue
                ev = json.loads(msg)
                if ev.get("turn") != 1:
                    continue
                if ev.get("type") == "tool" and ev.get("name") == "ask_manager":
                    saw_ask = True
                    break
                if ev.get("type") == "done":
                    break
            fails: list[str] = []
            if not saw_ask:
                fails.append("manager_request_not_delegated")
            if variant == "late":
                side_audio, _ = self.synth_irq(f"{item['id']}:side", side_text)
                rec2 = client.run_turn(2, side_audio, input_text=side_text, timeout=timeout)
                rec = client.run_late_turn(1, timeout=30.0, input_text=interrupt_text)
                full = rec.done_text or ""
                low = full.casefold()
                if not rec.late_events:
                    fails.append("late_message_missing")
                intro_re = re.search(r"about ([^:]+):", low)
                if not intro_re:
                    fails.append("late_intro_missing")
                elif len(intro_re.group(1).split()) > 8:
                    fails.append("late_intro_too_long")
                if rec.pcm is None or not rec.pcm:
                    fails.append("late_audio_missing")
                if not retranscript_of(rec, self.asr):
                    fails.append("late_answer_not_transcribed")
                if not (rec2.done_text or "").strip():
                    fails.append("newer_answer_missing")
                metrics = {
                    "classification": "late_manager_answer", "late_delivered": True,
                    "late_intro": intro_re.group(0) if intro_re else None,
                    "classification_correct": not fails, "mutual_cut_ok": True,
                }
                self.record_irq(suite_name, item, "late", rec, None, interrupt_text, kind,
                                expected="local", failures=fails, metrics=metrics,
                                item_checks={"no_filler": True, "no_duplication": False,
                                             "max_sentences": None, "check_spoken_audio": True,
                                             "no_digest": False},
                                transcript_override=interrupt_text,
                                core_mark=mark, core_expected=item.get("core"))
            else:
                never_text = "Never mind."
                never_audio, _ = self.synth_irq(f"{item['id']}:never", never_text)
                rec2 = client.run_turn(2, never_audio, input_text=never_text, timeout=timeout)
                if (rec2.done_text or "").strip():
                    fails.append("stop_not_silent")
                if rec2.pcm or rec2.audio_duration_s > 0:
                    fails.append("stop_had_audio")
                core_finished = False
                wait_until = time.perf_counter() + 5.0
                while time.perf_counter() < wait_until:
                    ev = self.core.evidence(mark)
                    if ev["acts"] or ev["speech"]:
                        core_finished = True
                        break
                    time.sleep(0.1)
                late_seen = False
                for _, msg in list(client._stash):
                    if isinstance(msg, bytes):
                        if len(msg) >= 4 and struct.unpack_from("<I", msg)[0] == 1:
                            late_seen = True
                    else:
                        try:
                            ev = json.loads(msg)
                            if ev.get("type") == "late" and ev.get("turn") == 1:
                                late_seen = True
                        except Exception:
                            pass
                poll_until = time.perf_counter() + 1.5
                while time.perf_counter() < poll_until:
                    msg = client._recv(0.1)
                    if msg is None:
                        continue
                    if isinstance(msg, bytes):
                        if len(msg) >= 4 and struct.unpack_from("<I", msg)[0] == 1:
                            late_seen = True
                    else:
                        try:
                            ev = json.loads(msg)
                            if ev.get("type") == "late" and ev.get("turn") == 1:
                                late_seen = True
                        except Exception:
                            pass
                if late_seen:
                    fails.append("late_delivered_after_forget")
                metrics = {
                    "classification": "stop_manager_pending",
                    "late_delivered": late_seen, "core_finished": core_finished,
                    "classification_correct": not fails, "mutual_cut_ok": True,
                }
                self.record_irq(suite_name, item, "forget", rec2, never_audio, never_text, kind,
                                expected="none", failures=fails, metrics=metrics,
                                item_checks={"silence": True, "no_action": True},
                                core_mark=mark, core_expected={})
        finally:
            client.close()

    def run_interruption_late(self, suite_name, item, kind, base_audio, prompt, int_audio, interrupt_text, timeout):
        variant = item.get("variant", "late")
        client = connect_ready(self.address, proc=self.proc)
        try:
            client.set_status(DEFAULT_DIGEST, 0)
            client.send_turn(1, int_audio)
            got_delegate = False
            deadline = time.perf_counter() + 30.0
            while time.perf_counter() < deadline:
                msg = client._recv(0.05)
                if msg is None:
                    continue
                if isinstance(msg, bytes):
                    continue
                ev = json.loads(msg)
                if ev.get("type") == "delegate" and ev.get("turn") == 1:
                    got_delegate = True
                    break
            if not got_delegate:
                rec = TurnRecord(turn_id=1, input_text=interrupt_text, rate=client.rate)
                self.record_irq(suite_name, item, "delegate", rec, int_audio, interrupt_text, kind,
                                expected="delegate", failures=["delegate_not_received"],
                                metrics={"classification_correct": False, "late_delivered": False})
                return
            if variant == "late":
                weather_text = "What's the weather?"
                weather_audio, _ = self.synth_irq(f"{item['id']}:weather", weather_text)
                rec2 = client.run_turn(2, weather_audio, input_text=weather_text,
                                       auto_delegate=True,
                                       delegate_reply="It is sunny and twenty-two degrees.",
                                       timeout=timeout)
                late_answer = "Started a session about the flaky test."
                client.send_speak(1, late_answer)
                rec = client.run_late_turn(1, timeout=30.0)
                full = rec.done_text or ""
                low = full.casefold()
                fails = []
                if not rec.late_events:
                    fails.append("late_message_missing")
                intro_re = re.search(r"about ([^:]+):", low)
                if not intro_re:
                    fails.append("late_intro_missing")
                elif len(intro_re.group(1).split()) > 8:
                    fails.append("late_intro_too_long")
                if "started a session" not in low:
                    fails.append("late_answer_missing")
                if not rec.pcm:
                    fails.append("late_audio_missing")
                if "sunny" not in (rec2.done_text or "").casefold():
                    fails.append("newer_answer_missing")
                metrics = {
                    "classification": "late_manager_answer", "late_delivered": True,
                    "late_intro": intro_re.group(0) if intro_re else None,
                    "classification_correct": not fails, "mutual_cut_ok": True,
                }
                self.record_irq(suite_name, item, "late", rec, None, interrupt_text, kind,
                                expected="local", failures=fails, metrics=metrics,
                                item_checks={"no_filler": True, "no_duplication": False,
                                             "max_sentences": None, "check_spoken_audio": True,
                                             "no_digest": False},
                                transcript_override=interrupt_text)
            else:
                never_text = "Never mind."
                never_audio, _ = self.synth_irq(f"{item['id']}:never", never_text)
                rec2 = client.run_turn(2, never_audio, input_text=never_text, timeout=timeout)
                forget_ok = bool(rec2.forget_pending)
                client.send_speak(1, "Started a session about the flaky test.")
                late_seen = False
                poll_until = time.perf_counter() + 1.0
                while time.perf_counter() < poll_until:
                    msg = client._recv(0.05)
                    if msg is None:
                        continue
                    if isinstance(msg, bytes):
                        continue
                    ev = json.loads(msg)
                    if ev.get("type") == "late" and ev.get("turn") == 1:
                        late_seen = True
                        break
                fails = []
                if not forget_ok:
                    fails.append("forget_pending_not_sent")
                if late_seen:
                    fails.append("late_delivered_after_forget")
                metrics = {
                    "classification": "stop_manager_pending",
                    "forget_pending_sent": forget_ok, "late_delivered": late_seen,
                    "classification_correct": not fails, "mutual_cut_ok": True,
                }
                self.record_irq(suite_name, item, "forget", rec2, never_audio, never_text, kind,
                                expected="none", failures=fails, metrics=metrics,
                                item_checks={"silence": True, "no_action": True})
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


def row_source_counts(rows: list[dict]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for row in rows:
        source = input_source_of(row.get("input_meta"))
        if source:
            counts[source] = counts.get(source, 0) + 1
    return dict(sorted(counts.items()))


def load_suite(name: str) -> dict:
    path = SUITES_DIR / SUITE_FILES[name]
    return json.loads(path.read_text())


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description="Manager voice evaluation runner (plan 86)")
    ap.add_argument("--mode", required=True, choices=["text", "audio2", "audio"])
    ap.add_argument("--input", choices=["phonon", "user"], default="phonon",
                    help="input speech source: Phonon synthesis (default) or user_wavs/<id>.wav where present")
    ap.add_argument("--synth", choices=["phonon", "libra"], default="phonon",
                    help="speech synthesis fallback: phonon (default) or pre-generated Libra-TTS cache (evals/out/libra/)")
    ap.add_argument("--suite", action="append", default=None,
                    help="suite name or 'all'; repeatable (default all)")
    ap.add_argument("--limit", type=int, default=0, help="limit items per suite (smoke runs)")
    ap.add_argument("--address", default=None, help="existing server address host:port; otherwise start our own")
    ap.add_argument("--port", type=int, default=0, help="port for the server we start (default: free port)")
    ap.add_argument("--via-core", action="store_true",
                    help="drive the voice through a scratch Nexus Core and its Manager (plan 86 suite 15)")
    ap.add_argument("--core-model", default="mock/manager_demo",
                    help="Manager model in the scratch Core (default scripted mock/manager_demo)")
    ap.add_argument("--core-seed", choices=["eval", "default"], default="eval",
                    help="scripted_manager_core seed: eval adds extra projects/sessions/pending items")
    ap.add_argument("--barge", choices=["off", "trelis", "bcdet"], default="off")
    ap.add_argument("--delegate-timeout", type=float, default=5.0, help="LFM_DELEGATE_TIMEOUT for our server")
    ap.add_argument("--timeout", type=float, default=180.0, help="per-turn receive timeout seconds")
    ap.add_argument("--judge", default="none", help="pluggable judge hook (only 'none' implemented)")
    ap.add_argument("--include-soak", action="store_true", help="run the 30-minute soak item")
    ap.add_argument("--label", default="pre-fix baseline",
                    help="report label; default marks this branch as the pre-text-fix baseline")
    ap.add_argument("--date", default=date.today().isoformat())
    args = ap.parse_args(argv)
    global INPUT_MODE
    INPUT_MODE = args.input
    synth.SYNTH_MODE = args.synth

    from .judge import get_judge
    judge = get_judge(args.judge)

    suites = args.suite or ["all"]
    chosen = []
    for s in suites:
        if s in ("12-interruptions", "12"):
            s = "interruptions"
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
    core = None
    if args.address:
        address = args.address
        server_desc = f"external at {address}"
    elif args.via_core:
        core = CoreContext(args.mode, model=args.core_model,
                           seed="" if args.core_seed == "default" else "eval",
                           barge=args.barge, delegate_timeout=args.delegate_timeout)
        core.start()
        address = core.address
        server_desc = (f"scratch Core {core.url} (home {core.home}, model {args.core_model}, "
                       f"seed {args.core_seed}, pid {core.proc.pid}, log {core.log_path}) -> LFM_MODEL={args.mode}")
    else:
        port = args.port or free_port()
        address = f"127.0.0.1:{port}"
        proc, log_path = start_server(args.mode, port, args)
        server_desc = f"own server on {address} (LFM_MODEL={args.mode}, LFM_TOOLS=manager, LFM_BARGE={args.barge}, pid {proc.pid}, log {log_path})"

    asr = CohereASR()
    runner = Runner(args, address, proc if not args.address else None, asr, judge, core=core)
    if args.address:
        # cannot sample an external process
        pass

    started = time.time()
    try:
        # Wait for readiness before starting the clock on the first item.
        probe = runner.connect()
        probe.close()
        for s in chosen:
            suite = load_suite(s)
            items = suite.get("items", [])
            if args.limit and args.limit > 0:
                items = items[: args.limit]
            print(f"== suite {s} ({len(items)} items) ==", flush=True)
            for item in items:
                if s == "interruptions" or str(item.get("kind", "")).startswith("I"):
                    runner.run_interruption(f"{suite['number']:02d}-{s}", suite, item)
                elif item.get("conversation") is not None:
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
        if core is not None:
            core.close()
        if log_path is not None and not args.address:
            pass

    command = "uv run python -m evals.run " + " ".join(shlex.quote(a) for a in (argv if argv is not None else sys.argv[1:]))
    notes = []
    if args.synth == "libra":
        notes.extend(synth.libra_notes())
        notes.append(
            "Non-speech inputs (silence, cough, laugh, door, keyboard, noise bursts) and 10 dB/0 dB SNR "
            "mixing remain synthetic and are applied on top of the Libra speech where the suite asks for them."
        )
    else:
        notes.extend([
            "Input speech synthesized with Phonon ptts using cached voices: phonon-31m-en default, "
            "phonon-13.3m-en default, phonon-13.3m-en Sterling (6MFfc37kq0sBjBjy), plus the approved "
            "downloaded catalogue voices Zoey, Juniper, Harper and Hadley when present in evals/out/voices/; "
            "normal speed, resampled to 16 kHz mono, cached in evals/out/inputs (gitignored).",
            "Recorded WAVs from lfm-voice/checks/wavs/ are used directly where the suite data names them.",
        ])
    notes += [
        "Every received turn is played on a client real-time playback clock; `heard` is sent after playback, "
        "and playback_stopped includes played_ms (current server ignores played_ms).",
        "Cohere re-transcription of returned audio uses " + COHERE_MODEL_ID + " rev " + COHERE_REVISION[:8] + " offline.",
        "MLX memory of the server process is not exposed cross-process; mlx_memory_mb is null and RSS of the "
        "server process tree is recorded per turn.",
    ]
    if args.input == "user":
        fallback = "Libra-TTS synthesis" if args.synth == "libra" else "Phonon synthesis"
        notes.append(
            f"Input mode user: {len(runner.user_voice_items)} items used recordings from "
            f"evals/user_wavs/ where present; other speech inputs used {fallback}."
        )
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
    if args.via_core and core is not None:
        notes.append(
            f"Through Core: scratch NEXUS10_HOME {core.home} under /tmp (deleted at exit), scratch Core log "
            f"{core.log_path}, Manager model {args.core_model}, Core seeded with NEXUS_SCRIPTED_SEED="
            f"{args.core_seed}; voice driven over Core's /api/manager/lfm/voice WebSocket."
        )
    results = {
        "meta": {
            "mode": args.mode,
            "via_core": args.via_core,
            "core_model": args.core_model if args.via_core else None,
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
            "input": args.input,
            "synth": args.synth,
            "user_voice_count": len(runner.user_voice_items),
            "user_voice_items": sorted(runner.user_voice_items),
            "input_source_counts": {k: len(v) for k, v in sorted(runner.input_source_inputs.items())},
            "input_source_row_counts": row_source_counts(runner.rows),
            "cohere_model": COHERE_MODEL_ID,
            "cohere_revision": COHERE_REVISION,
            "asr_error": asr.error,
            "elapsed_s": round(time.time() - started, 1),
            "notes": notes,
        },
        "rows": runner.rows,
    }
    mode_key = args.mode
    if args.via_core:
        mode_key += "-core-" + args.core_model.replace("/", "_")
    out_json = OUT / f"results-{args.date}-{mode_key}.json"
    out_json.write_text(json.dumps(results, indent=2))
    report_path = report.write_report(args.date, mode_key, results)
    print(f"USER VOICE used for {len(runner.user_voice_items)} items"
          + (f" ({', '.join(sorted(runner.user_voice_items))})" if runner.user_voice_items else ""))
    print("INPUT SOURCES (unique inputs): "
          + ", ".join(f"{k}={len(v)}" for k, v in sorted(runner.input_source_inputs.items())))
    print("INPUT SOURCES (rows): "
          + ", ".join(f"{k}={v}" for k, v in row_source_counts(runner.rows).items()))
    print(f"WROTE {out_json}")
    print(f"REPORT {report_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
