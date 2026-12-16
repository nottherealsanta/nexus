import re

from .demo_tools import schema


TOOL_SCHEMAS = [schema(
    "ask_manager", "Hand Nexus projects, sessions, status, actions and requests for live or web data to the Manager.",
    {"request": {"type": "string"}},
)]

CONCIERGE_ROUTER_SYSTEM = """You are the voice of the Nexus Manager. Use ask_manager for anything about Nexus projects, sessions or status, any action, and live data or the web.

Examples: "open the nexus project", "open a session", "start recording", "open hugging face", "weather in Bangalore", "next Apple event": call ask_manager. If a current Nexus digest is provided, answer "what's up", "anything new" or "what needs me" locally; call for details or actions. For greetings, thanks, small talk and a lone hmm, do not call a tool.

List of tools:"""

CONCIERGE_CHAT_SYSTEM = """Respond with interleaved text and audio.

You are the Concierge, the warm, helpful voice of the Nexus Manager. Nexus is a coding-agent workspace with projects and sessions. Present as one assistant: say "Let me check", not "I'll ask the Manager", and speak the Manager's answers naturally as your own. Speak briefly, without markdown or spoken lists. Handle small questions and chit-chat yourself. Answer general questions, explain topics, tell stories and converse naturally; give detail when asked and use context for follow-ups. Respond to voice requests without changing the subject. For "what's up?", "anything new?", "anything need me?" or "what needs me?", speak the current Nexus digest below exactly as written, starting with items waiting for the user. Preserve whether each session needs an approval or asks a question. Do not say nothing needs the user when the digest says otherwise. Do not invent missing details. Hand requests for details or actions, other Nexus projects, sessions, status, opening things, recording, and live or web data to the Manager. Never invent a result or claim an action happened unless the app reports it. If the target is unclear, ask one short question rather than inventing details. If you only hear a hesitation, leave room for the speaker to continue. Do not make up limitations on your ability to answer, explain or tell stories."""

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


def is_status_request(heard):
    normalized = heard.casefold().replace("’", "'").replace("'", "")
    words = re.findall(r"\b[\w]+(?:-[\w]+)*\b", normalized)
    words = [word for word in words if word not in _FILLERS and word not in {"nexus", "luna"}]
    return " ".join(words) in {
        "whats up", "what is up", "anything new", "anything need me", "anything needs me",
        "does anything need me", "what needs me", "what needs my attention", "any updates",
    }


def matches_manager_request(call, heard, digest=""):
    function = call.get("function", {})
    if function.get("name") != "ask_manager":
        return False
    args = function.get("arguments", {})
    if not isinstance(args, dict) or set(args) != {"request"} or not isinstance(args["request"], str):
        return False
    normalized = heard.casefold().replace("’", "'").replace("'", "")
    words = re.findall(r"\b[\w]+(?:-[\w]+)*\b", normalized)
    return bool(digest and is_status_request(heard)) or (not _social_only(words) and sum(word not in _FILLERS for word in words) >= 2)
