"""Focused model-free checks for the text-pipeline sanitizer, cap, filters and routing guards."""
import sys
from pathlib import Path
from threading import Event

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from lfm_voice.manager_tools import (  # noqa: E402
    digest_summary,
    is_silent_transcript,
    manager_status_context,
)
from lfm_voice.text_pipeline import (  # noqa: E402
    ChatSpeech,
    TextSanitizer,
    filter_spoken_text,
    guard_calls,
    is_filler_sentence,
    reply_text,
    safety_net,
    split_sentences,
)

DIGEST = (
    "2 sessions need you: 'Flaky test' asked a question; 'Auth refactor' is waiting "
    "for an approval. 1 running: 'Dictation cue'."
)


class FakeSpeaker:
    def __init__(self):
        self.said = []

    def say(self, text):
        self.said.append(text)


def feed_all(sanitizer, text, chunk=1):
    out = []
    for i in range(0, len(text), chunk):
        out.append(sanitizer.feed(text[i:i + chunk]))
    out.append(sanitizer.feed("", final=True))
    return "".join(out)


def test_duplicate_answers():
    for tag in ("</think", "</think>"):
        s = TextSanitizer()
        text = f"The sky is blue because of Rayleigh scattering.{tag}The sky is blue because sunlight scatters."
        out = feed_all(s, text)
        assert out == "The sky is blue because of Rayleigh scattering.", (tag, out)
        assert s.stop, tag
    for tag in ("</think", "</think>"):
        s = TextSanitizer()
        text = f"Let me check that for you.{tag}The capital of Spain is Madrid."
        out = feed_all(s, text)
        assert out.endswith("The capital of Spain is Madrid."), (tag, out)
        assert not s.stop and s.attempt_reset, tag
    s = TextSanitizer()
    out = feed_all(s, "The sky is blue.</think>The sky is blue.")
    assert out == "The sky is blue."
    assert s.stop


def test_sentence_split_and_cap():
    assert split_sentences("It is 4.2 meters. Dr. Smith agrees. Third one.") == [
        "It is 4.2 meters.", "Dr. Smith agrees.", "Third one.",
    ]
    speaker = FakeSpeaker()
    speech = ChatSpeech(speaker, max_sentences=2)
    for token in ["It is 4.2 ", "meters. Dr. Smith ", "agrees. A third ", "sentence is dropped."]:
        speech.feed(token)
    speech.finish()
    assert speaker.said == ["It is 4.2 meters.", "Dr. Smith agrees."], speaker.said
    assert speech.cap_reached
    assert speech.text() == "It is 4.2 meters. Dr. Smith agrees."
    assert "Dr. Smith agrees. A third sentence" in " ".join(
        s for s in ["It is 4.2 meters. Dr. Smith agrees. A third sentence is dropped."]
    )


def test_filler_filter_before_speech():
    assert is_filler_sentence("Let me check that for you.")
    assert is_filler_sentence("Let me know if you need anything in Nexus.")
    assert is_filler_sentence("I'm here and ready to help.")
    assert is_filler_sentence("What's on your mind?")
    assert not is_filler_sentence("The capital of Spain is Madrid.")
    kept = filter_spoken_text(
        "The capital of Spain is Madrid. Let me know if you need anything in Nexus. "
        "I'm here and ready to help. What's on your mind? Let me check that for you."
    )
    assert kept == "The capital of Spain is Madrid.", kept
    speaker = FakeSpeaker()
    speech = ChatSpeech(speaker)
    for chunk in ["The sky is blue because of Rayleigh ", "scattering. Let me check that for you. ",
                  "Let me know if you need anything. I'm here and ready to help."]:
        speech.feed(chunk)
    speech.finish()
    assert speaker.said == ["The sky is blue because of Rayleigh scattering."], speaker.said


def test_filler_only_transcripts():
    for heard in ["", "   ", "...", "?!", "hmm", "Hmm.", "uh", "uh, um", "oh", "Ah!", "mm", "er er", "hmm uh oh mm"]:
        assert is_silent_transcript(heard), heard
        assert safety_net(heard, DIGEST, 2, np.zeros(16000, dtype=np.float32), 40000) is None, heard
        assert guard_calls([], heard, DIGEST, 2, np.zeros(16000, dtype=np.float32),
                           manager=True, short_reply_samples=40000) == [], heard
    assert not is_silent_transcript("yes")
    assert not is_silent_transcript("Thank you")

    class FakeEngine:
        short_reply_samples = 40000
        last_regenerated = False

        def transcribe(self, audio):
            return "Oh"

        def process(self):
            raise AssertionError("model must not run for a filler-only transcript")

    events = []
    engine = FakeEngine()
    result = reply_text(engine, np.zeros(16000, dtype=np.float32), [], Event(), events.append,
                        delegate=lambda heard: "should not delegate", digest=DIGEST, pending=2)
    assert result == "", result
    assert events == [], events


def test_status_digest_vs_pending():
    audio = np.zeros(16000, dtype=np.float32)
    calls = guard_calls([], "Anything need me?", DIGEST, 2, audio,
                        manager=True, short_reply_samples=40000)
    assert calls == [{"function": {"name": "status_update", "arguments": {}}}], calls
    net = safety_net("Anything need me?", DIGEST, 2, audio, 40000)
    assert net == [{"function": {"name": "status_update", "arguments": {}}}], net
    pending = guard_calls([], "Option two.", DIGEST, 2, audio,
                          manager=True, short_reply_samples=40000)
    assert pending and pending[0]["function"]["name"] == "ask_manager", pending


def test_delegate_by_default_and_pending_replies():
    audio = np.zeros(32000, dtype=np.float32)  # 2.0 s: within the short-reply window
    for heard in ["Explain how rain happens.", "Tell me a quick joke.", "What is the capital of Spain?",
                  "Describe how a car engine works.",
                  "Can you, can you see like what is that tail remote thing?",
                  "Can you tell me about the other one?",
                  "Can you message it? What I just said?",
                  "No, I asked you to message it.",
                  "the blue waveform is not working."]:
        net = safety_net(heard, DIGEST, 2, audio, 40000)
        assert net and net[0]["function"]["name"] == "ask_manager", heard
    for heard in ["Hello! Hi there!", "thanks", "bye", "How are you?"]:
        assert safety_net(heard, DIGEST, 2, audio, 40000) is None, heard
        assert guard_calls([], heard, DIGEST, 2, audio,
                           manager=True, short_reply_samples=40000) == [], heard
    for heard in ["Yes", "No", "Allow it", "Option two.", "The second one.", "Postgres please",
                  "For the flaky test, use SQLite", "Tell auth refactor to use Postgres",
                  "What about option two?", "How about the second one?"]:
        assert safety_net(heard, DIGEST, 2, audio, 40000) is not None, heard
        call = guard_calls([], heard, DIGEST, 2, audio, manager=True, short_reply_samples=40000)
        assert call and call[0]["function"]["name"] == "ask_manager", (heard, call)


def test_digest_only_for_status_or_session_questions():
    assert digest_summary(DIGEST) == "2 sessions need you"
    chat = manager_status_context("What's the capital of Spain?", DIGEST)
    assert "2 sessions need you" in chat
    assert "'Flaky test'" not in chat
    status = manager_status_context("Anything need me?", DIGEST)
    assert "'Flaky test'" in status
    session = manager_status_context("What is the status of the auth refactor session?", DIGEST)
    assert "'Flaky test'" in session


if __name__ == "__main__":
    for name, fn in list(globals().items()):
        if name.startswith("test_") and callable(fn):
            fn()
            print("ok", name)
    print("all text pipeline checks passed")
