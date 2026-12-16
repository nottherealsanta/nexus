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

_FILLERS = {"hmm", "um", "uh", "er", "mm", "yeah", "okay", "ok", "right", "so", "well"}


def matches_manager_request(call, heard):
    function = call.get("function", {})
    if function.get("name") != "ask_manager":
        return False
    args = function.get("arguments", {})
    if not isinstance(args, dict) or set(args) != {"request"} or not isinstance(args["request"], str):
        return False
    words = re.findall(r"\b[\w]+(?:-[\w]+)*\b", heard.casefold())
    return sum(word not in _FILLERS and word != "mm-hmm" for word in words) >= 2
