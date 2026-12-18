import sys
import threading
import time
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from lfm_voice import text_pipeline as tp
from lfm_voice.manager_tools import is_local_conversation, is_request_for_core


DELEGATE_PHRASES = [
    "Can you, can you see like what is that tail remote thing?",
    "Can you tell me about the other one?",
    "Can you message it? What I just said?",
    "No, I asked you to message it.",
    "the blue waveform is not working.",
]

LOCAL_PHRASES = [
    "Hello! Hi there!",
    "thanks",
    "bye",
    "How are you?",
    "Thank you so much.",
    "Okay.",
]


class Cancelled:
    def is_set(self):
        return False


class FakeTTS:
    def synth(self, text, voice=None):
        return np.ones(240, dtype=np.float32)


class FakeSpeaker:
    instances = []

    def __init__(self, tts, voice, rate, cancelled, emit, log=None):
        self.rate = rate or 24000
        self.cancelled = cancelled
        self.emit = emit
        self.spoke = False
        self.output_samples = 0
        self.said = []
        FakeSpeaker.instances.append(self)

    def say(self, text):
        text = (text or "").strip()
        if not text or self.cancelled.is_set():
            return
        self.said.append(text)
        self.spoke = True
        self.output_samples += 240
        self.emit({"type": "text", "text": text})


class FakeProcessor:
    def apply_chat_template(self, *args, **kwargs):
        return "prompt"


class FakeEngine:
    def __init__(self, heard):
        self.heard = heard
        self.tts = FakeTTS()
        self.tts_voice = "test"
        self.output_rate = 24000
        self.short_reply_samples = 16000 * 5 // 2
        self.processor = FakeProcessor()
        self.model = object()
        self.last_result = {}
        self.last_heard = None
        self.last_raw = ""
        self.last_regenerated = False

    def transcribe(self, audio):
        return self.heard


@pytest.fixture(autouse=True)
def fake_speaker(monkeypatch):
    FakeSpeaker.instances = []
    monkeypatch.setattr(tp, "PhononSpeaker", FakeSpeaker)


def test_real_call_delegate_phrases():
    for phrase in DELEGATE_PHRASES:
        assert not is_local_conversation(phrase), phrase
        assert is_request_for_core(phrase), phrase
        assert tp.is_core_request(phrase), phrase
        calls = tp.safety_net(phrase, "", 0, np.zeros(1600, dtype=np.float32), 40000)
        assert calls == [{"function": {"name": "ask_manager", "arguments": {"request": phrase}}}]


def test_social_and_ack_phrases_stay_local():
    for phrase in LOCAL_PHRASES:
        assert is_local_conversation(phrase), phrase
        assert not is_request_for_core(phrase), phrase
        assert tp.safety_net(phrase, "", 0, np.zeros(1600, dtype=np.float32), 40000) is None


def test_status_and_pending_keep_existing_logic():
    digest = "2 sessions need you"
    status = tp.safety_net("What's up?", digest, 0, np.zeros(1600, dtype=np.float32), 40000)
    assert status == [{"function": {"name": "status_update", "arguments": {}}}]
    empty = tp.safety_net("What's up?", "", 0, np.zeros(1600, dtype=np.float32), 40000)
    assert empty[0]["function"]["name"] == "ask_manager"
    pending = tp.safety_net("Yes.", digest, 1, np.zeros(1600, dtype=np.float32), 40000)
    assert pending == [{"function": {"name": "ask_manager", "arguments": {"request": "Yes."}}}]
    assert tp.safety_net("thanks", digest, 1, np.zeros(1600, dtype=np.float32), 40000) is None


def test_reply_text_delegates_real_call_phrases_immediately(monkeypatch):
    monkeypatch.setattr(tp, "DELEGATE_ACK_DELAY_S", 1.0)

    def fail_generate(*args, **kwargs):
        raise AssertionError("local LLM generation must not run before delegation")
        yield  # pragma: no cover

    monkeypatch.setattr(tp, "stream_generate", fail_generate)
    for phrase in DELEGATE_PHRASES:
        engine = FakeEngine(phrase)
        emitted = []
        delegated = []

        def delegate(heard):
            delegated.append(heard)
            return "TailRemote is a session."

        out = tp.reply_text(
            engine, np.zeros(1600, dtype=np.float32), [], Cancelled(), emitted.append,
            delegate=delegate,
        )
        assert delegated == [phrase]
        assert "TailRemote is a session." in out
        assert any(e.get("text") == "TailRemote is a session." for e in emitted)


def test_reply_text_social_runs_local_chat_without_delegating(monkeypatch):
    def fake_stream_generate(*args, **kwargs):
        yield SimpleNamespace(text="Hi there! How can I help?")

    monkeypatch.setattr(tp, "stream_generate", fake_stream_generate)
    for phrase in ["Hello! Hi there!", "thanks", "bye"]:
        engine = FakeEngine(phrase)
        emitted = []
        delegated = []
        out = tp.reply_text(
            engine, np.zeros(1600, dtype=np.float32), [], Cancelled(), emitted.append,
            delegate=lambda heard: delegated.append(heard) or "manager",
        )
        assert not delegated, phrase
        assert out
        assert any(e.get("type") == "text" for e in emitted)


def test_control_phrases_stay_local_and_forget_pending():
    for phrase in ["wait", "hold on", "never mind"]:
        engine = FakeEngine(phrase)
        emitted = []
        delegated = []
        out = tp.reply_text(
            engine, np.zeros(1600, dtype=np.float32), [], Cancelled(), emitted.append,
            delegate=lambda heard: delegated.append(heard) or "manager",
        )
        assert out == ""
        assert not delegated
        assert engine.last_result["forget_pending"] is True


def test_delegate_ack_only_when_slow_and_rotates_once_per_turn(monkeypatch):
    acks = []

    def slow(heard):
        time.sleep(0.05)
        return "Done."

    def speak(text):
        acks.append(text)

    text, ack = tp.delegate_with_ack("request", slow, speak, threading.Event(), ack_delay=0.01)
    assert text == "Done."
    assert ack in tp.DELEGATE_ACKS
    assert len(acks) == 1

    acks.clear()
    text, ack2 = tp.delegate_with_ack("request", slow, speak, threading.Event(), ack_delay=0.01)
    assert text == "Done."
    assert len(acks) == 1
    assert ack2 != ack
    assert (tp.DELEGATE_ACKS.index(ack2) - tp.DELEGATE_ACKS.index(ack)) % len(tp.DELEGATE_ACKS) == 1

    acks.clear()
    text, ack = tp.delegate_with_ack("quick", lambda heard: "Quick.", speak, threading.Event(), ack_delay=1.0)
    assert text == "Quick."
    assert not acks
    assert ack == ""


def test_near_duplicate_consecutive_sentences_suppressed():
    assert tp.is_near_duplicate_sentence(
        "The build finished and everything works.",
        "The build finished and everything is working.",
    )
    speaker = FakeSpeaker(FakeTTS(), None, 24000, Cancelled(), lambda event: None)
    chat = tp.ChatSpeech(speaker)
    chat.feed("The build finished and everything works. ")
    chat.feed("The build finished and everything is working. ")
    chat.finish()
    assert chat.text() == "The build finished and everything works."
    assert speaker.said == ["The build finished and everything works."]
    assert tp.dedupe_sentences(
        "The build finished and everything works. The build finished and everything is working."
    ) == "The build finished and everything works."
