import re

from .demo_tools import schema


TOOL_SCHEMAS = [
    schema("status_update", "Give the current Nexus status update.", {}),
    schema("ask_manager", "Hand Nexus projects, sessions, status, actions and requests for live or web data to the Manager.",
           {"request": {"type": "string"}}),
]

CONCIERGE_ROUTER_SYSTEM = """You are the voice of the Nexus Manager. Use ask_manager for anything except pure greetings, thanks, farewells, short acknowledgements and a lone hmm.

Use status_update for "what's up", "anything new", "anything need me", "what needs me" or "give me an update". Use ask_manager for every question or request, including Nexus projects, sessions, actions, and live or web data: "open the nexus project", "open a session", "start recording", "open hugging face", "weather in Bangalore", "next Apple event". For pure greetings, thanks, small talk and a lone hmm, do not call a tool.

List of tools:"""

CONCIERGE_CHAT_SYSTEM = """Respond with interleaved text and audio.

You are the Concierge, the warm, helpful voice of the Nexus Manager. Nexus is a coding-agent workspace with projects and sessions. Present as one assistant: say "Let me check", not "I'll ask the Manager", and speak the Manager's answers naturally as your own. Speak briefly, without markdown or spoken lists. Handle small questions and chit-chat yourself. Answer general questions, explain topics, tell stories and converse naturally; give detail when asked and use context for follow-ups. Respond to voice requests without changing the subject. Hand requests for details or actions, other Nexus projects, sessions, status, opening things, recording, and live or web data to the Manager. Never invent a result or claim an action happened unless the app reports it. If the target is unclear, ask one short question rather than inventing details. If you only hear a hesitation, leave room for the speaker to continue. Do not make up limitations on your ability to answer, explain or tell stories."""

CONCIERGE_TEXT_SYSTEM = """You are the Concierge, the warm, helpful voice of the Nexus Manager. Nexus is a coding-agent workspace with projects and sessions. Speak as one assistant, never "I'll ask the Manager", and speak the Manager's answers naturally as your own.

You only answer pure greetings, thanks, farewells, short acknowledgements and small talk locally. Delegate every question or request, about Nexus or the world, with ask_manager immediately; use status_update for "what's up", "anything new", "anything need me", "what needs me" or "give me an update". Never state or guess facts about Nexus projects, sessions or status yourself: those always come from the Manager or an explicit status update.

When you reply locally, answer in at most two short spoken sentences. Start with the answer itself: no filler introductions like "That's a great question" or "Sure", and no generic offers or questions such as "Let me know if you need anything", "I'm here and ready to help", or "What's on your mind?". Use plain spoken words only: no emoji, no markdown, no bullets or spoken lists. Never claim an action or check that isn't happening. If you only hear a hesitation, leave room for the speaker to continue.

List of tools:"""

CONCIERGE_TEXT_CHAT_SYSTEM = """Reply with plain text only, in at most two short spoken sentences. No emoji, no markdown, no bullets or spoken lists. Start with the answer itself: no filler introductions like "That's a great question" or "Sure", and no generic offers or questions such as "Let me know if you need anything", "I'm here and ready to help", or "What's on your mind?".

You are the Concierge, the warm, helpful voice of the Nexus Manager. You only handle pure greetings, thanks, farewells, short acknowledgements and small talk locally. Never answer questions, give explanations or state facts about Nexus projects, sessions, status or the world: those are handed to the Manager. Never claim an action or check that isn't happening. If you only hear a hesitation, leave room for the speaker to continue."""

_FILLERS = {"hmm", "hm", "hmmm", "mhm", "um", "uh", "er", "mm", "mm-hmm", "yeah", "okay", "ok", "right", "so", "well"}

# Match only a complete social utterance, not a greeting attached to a request.
_SOCIAL_PHRASES = (
    "hi", "hi there", "hello", "hello there", "hey", "hey there", "hiya",
    "good morning", "good afternoon", "good evening", "morning",
    "how are you", "how are you today", "how are you feeling today",
    "hows your day", "how is your day", "hows your day going", "how is your day going",
    "how is it going", "whats up", "what is up",
    "thanks", "thanks a lot", "thank you", "thank you so much",
    "thats great", "that is great", "cool", "nice", "awesome", "sounds good",
    "nice to meet you", "goodbye", "bye", "bye bye", "bye for now",
    "see you", "see you later", "good night",
)
_SOCIAL_WORDS = tuple(tuple(phrase.split()) for phrase in _SOCIAL_PHRASES)
_SOCIAL_PADDING = _FILLERS | {"nexus", "luna", "you"}

# Short standalone acknowledgements that are conversation, not a request for the Manager.
_ACK_PHRASES = {
    "ok", "okay", "alright", "all right", "sure", "right", "got it", "i see",
    "cool", "nice", "great", "perfect", "good", "awesome",
    "yes", "yeah", "yep", "no", "nope", "fine", "sounds good", "makes sense", "understood",
}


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


_SILENT_WORDS = {
    "hmm", "hm", "hmmm", "mhm", "mm", "mmm", "mmhm", "mmhmm", "uh", "uhh", "uhhuh", "um", "umm",
    "oh", "ooh", "ah", "ahh", "er", "erm", "eh", "ahem",
}
_SILENT_PHRASES = {"uh huh", "uh-huh", "mm hm", "mm hm", "mm-hmm", "mhm", "mm"}


def is_silent_transcript(heard):
    """Empty, punctuation-only or filler-only transcript (hmm, uh, oh, mm, uh-huh, ...)."""
    if not isinstance(heard, str):
        return True
    normalized = " ".join(re.findall(r"[a-z]+", heard.casefold().replace("\u2019", "'")))
    if not normalized or normalized in _SILENT_PHRASES:
        return True
    tokens = normalized.split()
    return all(token in _SILENT_WORDS for token in tokens)


def is_session_question(heard):
    return isinstance(heard, str) and bool(re.search(r"\bsessions?\b", heard.casefold()))


def digest_summary(digest):
    d = (digest or "").strip()
    if not d:
        return ""
    head = d.split("\n", 1)[0].split(":", 1)[0].strip()
    if not head:
        head = re.split(r"(?<=[.!?])\s+", d, maxsplit=1)[0].strip()
    return head[:200]


def manager_status_context(heard, digest):
    """Full digest only for status/session questions; otherwise a one-line count."""
    if not digest:
        return ""
    if is_status_request(heard) or is_session_question(heard):
        return f"\n\nRight now in Nexus:\n{digest[:600]}"
    summary = digest_summary(digest)
    return f"\n\nRight now in Nexus:\n{summary}" if summary else ""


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
    return bool(digest and is_status_request(heard)) or (
        not is_local_conversation(heard) and sum(word not in _FILLERS for word in words) >= 2
    )


def _normalized_words(heard):
    normalized = (heard or "").casefold().replace("\u2019", "'").replace("'", "")
    return re.findall(r"\b[\w]+(?:-[\w]+)*\b", normalized)


def is_local_conversation(heard):
    """Pure social talk or a short standalone acknowledgement; everything else goes to the Manager."""
    if not isinstance(heard, str):
        return False
    words = _normalized_words(heard)
    if not words:
        return False
    if _social_only(words):
        return True
    return " ".join(words) in _ACK_PHRASES


def is_request_for_core(heard):
    """True unless heard is empty, filler, pure social talk or a short acknowledgement."""
    return not is_local_conversation(heard) and bool(_normalized_words(heard))


# "yeah" is in _FILLERS, so decision words are checked first; okay/ok/right alone stay acknowledgements.
_DECISION_WORDS = {"yes", "yeah", "yep", "sure", "allow", "approve", "no", "nope", "deny", "dont", "reject", "stop",
                   "option", "first", "second", "third", "one", "two", "three"}
_CHOICE_WORDS = {"option", "first", "second", "third", "allow", "approve", "deny", "reject"}

# A general-knowledge or chit-chat request is not an answer to a pending question, even when it is short.
_GENERAL_REQUEST = re.compile(
    r"^(?:(?:hey|ok|okay|please|so|well)\s+)*"
    r"(?:explain|describe|define|translate|summarize|write|compose|calculate|solve|compare|"
    r"tell\s+me\s+(?:a|an|the|some|about|how|why|what|more)\b|"
    r"what|why|how|who|when|where|which)\b",
    re.I,
)


def is_pending_reply(heard):
    """A short reply to a waiting question or approval: a decision or answer word, or any non-social, non-filler word."""
    normalized = (heard or "").casefold().replace("\u2019", "'").replace("'", "")
    words = re.findall(r"\b[\w]+(?:-[\w]+)*\b", normalized)
    if _GENERAL_REQUEST.match((heard or "").strip()):
        # "What about option two?" still answers the pending item; "What is two plus two?" does not.
        return any(word in _CHOICE_WORDS for word in words)
    return any(word in _DECISION_WORDS for word in words) or is_request_for_core(heard)


_LONGFORM_PATTERNS = (
    re.compile(r"\btell (?:me|us) (?:a |the )?(?:long |short |little |detailed |full )?(?:story|tale|history|explanation)\b"),
    re.compile(r"\b(?:a|the) long (?:story|tale|explanation)\b"),
    re.compile(r"\b(?:in|with|give me) (?:great |full |more )?detail\b"),
    re.compile(r"\b(?:detailed|long-form|longform|thorough) (?:explanation|answer|story|description)\b"),
    re.compile(r"\bexplain\b.*\b(?:in detail|in depth|thoroughly|step by step|fully|at length)\b"),
    re.compile(r"\b(?:describe|walk me through|go through|elaborate on|tell me about)\b.*\b(?:in detail|in depth|thoroughly|step by step|at length)\b"),
    re.compile(r"\b(?:elaborate|go into detail|tell me more about how)\b"),
)


def is_longform_request(heard):
    """Explicit long-form request: lift the 2-sentence chat cap (up to about 45 s of speech)."""
    if not isinstance(heard, str):
        return False
    text = heard.casefold().replace("\u2019", "'").strip()
    return any(pattern.search(text) for pattern in _LONGFORM_PATTERNS)
