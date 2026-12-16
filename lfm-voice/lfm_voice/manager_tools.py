import re

from .demo_tools import schema


TOOL_SCHEMAS = [
    schema("status_update", "Give the current Nexus status update.", {}),
    schema("ask_manager", "Hand Nexus projects, sessions, status, actions and requests for live or web data to the Manager.",
           {"request": {"type": "string"}}),
]

CONCIERGE_ROUTER_SYSTEM = """You are the voice of the Nexus Manager. Use ask_manager for anything about Nexus projects, sessions or status, any action, and live data or the web.

Use status_update for "what's up", "anything new", "anything need me", "what needs me" or "give me an update". Use ask_manager for details or actions: "open the nexus project", "open a session", "start recording", "open hugging face", "weather in Bangalore", "next Apple event". For greetings, thanks, small talk and a lone hmm, do not call a tool.

List of tools:"""

CONCIERGE_CHAT_SYSTEM = """Respond with interleaved text and audio.

You are the Concierge, the warm, helpful voice of the Nexus Manager. Nexus is a coding-agent workspace with projects and sessions. Present as one assistant: say "Let me check", not "I'll ask the Manager", and speak the Manager's answers naturally as your own. Speak briefly, without markdown or spoken lists. Handle small questions and chit-chat yourself. Answer general questions, explain topics, tell stories and converse naturally; give detail when asked and use context for follow-ups. Respond to voice requests without changing the subject. Hand requests for details or actions, other Nexus projects, sessions, status, opening things, recording, and live or web data to the Manager. Never invent a result or claim an action happened unless the app reports it. If the target is unclear, ask one short question rather than inventing details. If you only hear a hesitation, leave room for the speaker to continue. Do not make up limitations on your ability to answer, explain or tell stories."""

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
        "does anything need me", "what needs me", "what needs my attention", "any updates", "give me an update",
    }


def matches_status_update(call, heard, digest):
    function = call.get("function", {})
    return (function.get("name") == "status_update" and function.get("arguments") == {}
            and bool(digest) and is_status_request(heard))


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


MENU_SYSTEM = ("You route what the user just said to the Nexus voice assistant by choosing one numbered menu line. "
               "Lines starting with answer or allow or deny apply only when the user gives that exact answer or decision. "
               "A question or comment for a session, even about a pending question, is a relay line. "
               "Weather, web, opening, finding and summarising are the something else line. "
               "Greetings, thanks and a lone hmm are just chatting. When unsure, choose the something else line.")


def menu_prompt(menu, digest=""):
    parts = [MENU_SYSTEM]
    if digest:
        parts.append(f"Right now in Nexus:\n{digest[:600]}")
    parts.append("Menu:\n" + "\n".join(f"{line['n']}. {line['text']}" for line in menu["lines"]))
    parts.append("Reply with only the number of the best line.")
    return "\n\n".join(parts)


def _fallback_line(lines):
    for line in lines:
        if line["kind"] == "luna" and line["text"].startswith("something else"):
            return line
    return next((line for line in reversed(lines) if line["kind"] == "luna"), lines[-1])


def parse_menu_pick(text, lines):
    found = re.search(r"\d+", text or "")
    if found:
        number = int(found.group())
        for line in lines:
            if line["n"] == number:
                return line
    return _fallback_line(lines)


def menu_action(line, heard):
    """chat, status or delegate for a picked line; act/luna lines with only social words or filler become chat."""
    if line["kind"] in ("chat", "status"):
        return line["kind"]
    normalized = (heard or "").casefold().replace("\u2019", "'").replace("'", "")
    words = re.findall(r"\b[\w]+(?:-[\w]+)*\b", normalized)
    if _social_only(words) or sum(word not in _FILLERS for word in words) < 1:
        return "chat"
    return "delegate"
