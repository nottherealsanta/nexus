import re

from .demo_tools import schema


TOOL_SCHEMAS = [schema(
    "ask_manager",
    "Hand to the Nexus Manager anything about Nexus projects, sessions, coding work or their status, any action, and anything needing live data or the web (weather, news, search).",
    {"request": {"type": "string"}},
)]

MANAGER_ROUTER_SYSTEM = """Respond with function calls when the user makes a request for the Manager.

Use ask_manager for anything about Nexus projects, sessions, coding work or their status, any action, and anything needing live data or the web (weather, news, search). For greetings, small talk, thanks, or a lone "hmm" or "um", do not call a tool. For other requests, do not call a tool.

List of tools:"""

_FILLERS = {"hmm", "um", "uh", "er", "mm", "mm-hmm", "yeah", "okay", "ok", "right", "so", "well"}

# Match only a complete social utterance, not a greeting attached to a request.
_SOCIAL_PHRASES = (
    "hi", "hello", "hey", "good morning", "good evening",
    "how are you", "hows your day", "how is your day", "hows your day going", "how is your day going",
    "how is it going", "whats up", "what is up",
    "thanks", "thank you", "thats great", "that is great", "cool", "nice", "awesome", "sounds good",
    "goodbye", "bye", "see you", "good night",
)
_SOCIAL_WORDS = tuple(tuple(phrase.split()) for phrase in _SOCIAL_PHRASES)
_SOCIAL_PADDING = _FILLERS | {"nexus", "luna", "you"}


def _social_only(words):
    # Acknowledgements may combine phrases ("thanks, that's great").
    reachable = {(0, False)}
    for pos in range(len(words)):
        for used_phrase in (False, True):
            if (pos, used_phrase) not in reachable:
                continue
            if words[pos] in _SOCIAL_PADDING:
                reachable.add((pos + 1, used_phrase))
            for phrase in _SOCIAL_WORDS:
                end = pos + len(phrase)
                if tuple(words[pos:end]) == phrase:
                    reachable.add((end, True))
    return (len(words), True) in reachable


def matches_manager_request(call, heard):
    function = call.get("function", {})
    if function.get("name") != "ask_manager":
        return False
    args = function.get("arguments", {})
    if not isinstance(args, dict) or set(args) != {"request"} or not isinstance(args["request"], str):
        return False
    normalized = heard.casefold().replace("’", "'").replace("'", "")
    words = re.findall(r"\b[\w]+(?:-[\w]+)*\b", normalized)
    return not _social_only(words) and sum(word not in _FILLERS for word in words) >= 2
