from threading import Event

from lfm_voice.manager_tools import matches_manager_request
from lfm_voice.server import VoiceModel


call = {"function": {"name": "ask_manager", "arguments": {"request": "weather"}}}
blocked = [
    "hmm um mm-hmm okay", "well weather", "Hi!", "hello, Luna", "hey Nexus",
    "good morning", "good evening", "How are you?", "how's your day going?",
    "how's your day", "How is it going?", "what's up?", "thanks",
    "Thank you, Nexus!", "that's great", "cool", "nice", "awesome", "sounds good",
    "goodbye", "bye", "see you", "good night", "well, hello, Luna, um", "Thanks, that's great.",
]
# The reference clip says "How's your day going?"; it is a social variant of how's your day.
for heard in blocked:
    assert not matches_manager_request(call, heard), heard
for heard in ["um current weather", "Thanks, can you check my sessions?", "hello Nexus check my sessions",
              "what's up with my sessions", "good morning show the news", "nice weather today"]:
    assert matches_manager_request(call, heard), heard
assert not matches_manager_request({"function": {"name": "other", "arguments": {}}}, "current weather")

# Force a router call and social ASR, then verify the same turn takes the chat pass.
engine = object.__new__(VoiceModel)
passes = []

def stream(messages, clips, cancelled, emit, *, mode, **kwargs):
    passes.append(mode)
    if kwargs.get("tools"):
        return '<tool_call><function=ask_manager><parameter=request>hello</parameter></function></tool_call>', False
    if mode == "text":
        return "hello Luna", False
    assert mode == "interleaved"
    return "Hello!", True

engine.stream_reply = stream

def delegate(heard):
    raise AssertionError(f"unexpected delegation: {heard}")

assert engine.reply(object(), [], Event(), lambda event: None, delegate=delegate) == "Hello!"
assert passes == ["text", "text", "interleaved"], passes
print(f"manager guard checks passed: {len(blocked)} social/filler cases, 6 request cases")
print(f"blocked router call falls through to chat: {passes}")
