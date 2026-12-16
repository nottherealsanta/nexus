import json
import re


ROOMS = ("kitchen", "living room", "bedroom")
ROOM = {"type": "string", "enum": list(ROOMS), "description": "The explicitly named room."}


def schema(name, description, properties):
    return {"type": "function", "function": {
        "name": name,
        "description": description,
        "parameters": {
            "type": "object", "properties": properties,
            "required": list(properties), "additionalProperties": False,
        },
    }}


TOOL_SCHEMAS = [
    schema("set_light", "Turn a simulated room light on or off. Does not control a real device.", {
        "room": ROOM, "state": {"type": "string", "enum": ["on", "off"]},
    }),
    schema("get_light_state", "Check whether the simulated light in a room is on or off.", {"room": ROOM}),
    schema("get_demo_weather", "Get one fictional weather report for the demo. Not live weather.", {}),
]

CALL = re.compile(r"\s*<tool_call>\s*<function=([a-z_]+)>\s*(.*?)</function>\s*</tool_call>", re.DOTALL)
PARAM = re.compile(r"\s*<parameter=([a-z_]+)>\s*([^<>]*?)\s*</parameter>")


def parse_calls(text):
    """Accept only a complete sequence of native LFM tool-call blocks."""
    calls = []
    pos = 0
    while pos < len(text):
        match = CALL.match(text, pos)
        if match is None or len(calls) == 3:
            return []
        name, body = match.groups()
        args = {}
        offset = 0
        while body[offset:].strip():
            parameter = PARAM.match(body, offset)
            if parameter is None or parameter[1] in args:
                return []
            key, value = parameter.groups()
            try:
                args[key] = json.loads(value)
            except (ValueError, RecursionError):
                args[key] = value
            offset = parameter.end()
        calls.append({"type": "function", "function": {"name": name, "arguments": args}})
        pos = match.end()
    return calls


def matches_request(call, transcript):
    """Restrict demo actions to intent and arguments stated in the latest audio."""
    name = call["function"]["name"]
    args = call["function"]["arguments"]
    spoken = transcript.casefold()
    if name == "get_demo_weather":
        return bool(re.search(r"\b(?:weather|forecast|temperature|rain|raining|rainy|snow|snowing|snowy)\b", spoken))
    if name not in {"set_light", "get_light_state"}:
        return False
    room = args.get("room")
    if room not in ROOMS or not re.search(rf"\b{re.escape(room)}\b", spoken):
        return False
    if not re.search(r"\b(?:lights?|lamps?)\b", spoken):
        return False
    if name == "get_light_state":
        return True
    state = args.get("state")
    return state in ("on", "off") and bool(re.search(rf"\b{state}\b", spoken))


class DemoTools:
    """Per-conversation state; nothing can reach hardware or the network."""

    def __init__(self):
        self.lights = dict.fromkeys(ROOMS, "off")

    def execute(self, call):
        name = call["function"]["name"]
        args = call["function"]["arguments"]
        room = args.get("room")
        state = args.get("state")
        if name == "set_light" and args.keys() == {"room", "state"} and room in ROOMS and state in ("on", "off"):
            self.lights[room] = state
            return {"ok": True, "simulated": True, "room": room, "state": state,
                    "summary": f"The simulated {room} light is now {state}."}
        if name == "get_light_state" and args.keys() == {"room"} and room in ROOMS:
            state = self.lights[room]
            return {"ok": True, "simulated": True, "room": room, "state": state,
                    "summary": f"The simulated {room} light is {state}."}
        if name == "get_demo_weather" and not args:
            return {"ok": True, "simulated": True, "temperature_c": 22, "conditions": "sunny",
                    "summary": "The fictional demo forecast is sunny and 22 degrees Celsius."}
        return {"ok": False, "simulated": True, "summary": "That demo action wasn't run. Check the tool and its arguments."}
