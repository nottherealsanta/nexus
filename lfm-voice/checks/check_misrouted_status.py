"""A router status_update on a real request still delegates; social/empty speech stays chat. No model needed."""
from threading import Event

import numpy as np

from lfm_voice.server import VoiceModel

engine = object.__new__(VoiceModel)
STATUS = '<tool_call><function=status_update></function></tool_call>'


def run(heard, digest="2 sessions need you", pending=0, seconds=1.0, router=STATUS):
    delegated, modes = [], []

    def stream(messages, clips, cancelled, emit, *, mode, **kwargs):
        modes.append(mode)
        if kwargs.get("tools"):
            return router, False
        if mode == "text":
            return heard, False
        return ("Hi!", True) if mode == "interleaved" else ("", True)

    engine.stream_reply = stream
    engine.transcribe = lambda audio, heard=heard: heard
    engine.reply(np.zeros(int(16000 * seconds), dtype=np.float32), [], Event(), lambda _: None,
                 delegate=lambda h: delegated.append(h) or "ok", digest=digest, pending=pending)
    return delegated, modes


for heard in ["No, don't let auth refactor do that", "Ask the dictation cue session whether it is still running",
              "For the flaky test, use SQLite", "Stop"]:
    assert run(heard)[0] == [heard], heard
for heard in ["How's your day going?", "Thanks, that's great", "Hmm", ""]:
    delegated, modes = run(heard)
    assert delegated == [] and "interleaved" in modes, heard
delegated, modes = run("What's up?")
assert delegated == [] and "interleaved" not in modes

# Short bare replies to something Core announced (pending > 0), whether the router said nothing or status_update.
for router in (STATUS, "Sure."):
    for heard in ["Yes", "No", "Allow it", "Option one", "The second one", "Postgres please", "Yeah", "Don't do that"]:
        assert run(heard, pending=1, router=router)[0] == [heard], (router, heard)
    for heard in ["Hmm", "Thanks", "How's your day going?", "Okay", "OK", "Right", ""]:
        delegated, modes = run(heard, pending=1, router=router)
        assert delegated == [] and "interleaved" in modes, (router, heard)

for heard in ["Yes", "No", "Allow it", "Option one"]:
    delegated, modes = run(heard, pending=0, router="Sure.")
    assert delegated == [] and "interleaved" in modes, heard
assert run("Yes", pending=1, seconds=3.0, router="Sure.")[0] == []  # longer than 2.5 s: not treated as a bare reply
print("misrouted status_update checks passed")
