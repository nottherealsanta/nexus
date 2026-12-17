from threading import Event

from lfm_voice.manager_tools import matches_manager_request, matches_status_update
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
engine.transcribe = lambda audio: "hello Luna"

def delegate(heard):
    raise AssertionError(f"unexpected delegation: {heard}")

assert engine.reply(object(), [], Event(), lambda event: None, delegate=delegate) == "Hello!"
assert passes == ["text", "interleaved"], passes
assert matches_manager_request(call, "what's up?", "There is a pending approval.")
assert matches_manager_request(call, "anything new?", "There is a pending approval.")
assert matches_manager_request(call, "What's up with the wake word session?", "There is a pending approval.")

status_call = {'function': {'name': 'status_update', 'arguments': {}}}
assert matches_status_update(status_call, "what's up?", 'pending approval')
assert matches_status_update(status_call, 'give me an update', 'pending approval')
assert not matches_status_update(status_call, "what's up?", '')
assert not matches_status_update(status_call, 'show the wake word session', 'pending approval')
status_prompts = []
events = []
def status_stream(messages, clips, cancelled, emit, *, mode, **kwargs):
    status_prompts.append(messages[0]['content'])
    if kwargs.get('tools'):
        return '<tool_call><function=status_update></function></tool_call>', False
    if mode == 'text':
        return "What's up?", False
    assert mode == 'audio' and messages[1]['content'] in ('x' * 600, 'delegated')
    return '', True
engine.stream_reply = status_stream
engine.transcribe = lambda audio: "What's up?"
assert engine.reply(object(), [], Event(), events.append, delegate=delegate, digest='x' * 700) == 'x' * 600
assert events == [{'type': 'tool', 'name': 'status_update', 'text': 'Checking'}]
assert ('Right now in Nexus:\n' + 'x' * 600) in status_prompts[0]
assert 'x' * 601 not in status_prompts[0]
assert engine.reply(object(), [], Event(), events.append, delegate=lambda heard: 'delegated', digest='') == 'delegated'
print('status tool speaks the capped digest; no digest delegates')
print(f"manager guard checks passed: {len(blocked)} social/filler cases, 6 request cases")
print(f"blocked router call falls through to chat: {passes}")
