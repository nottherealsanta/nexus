"""JSON encoding for messages and events: storage and the HTTP API use it.

Parts and messages round-trip exactly (`message_from_json(message_to_json(m)) == m`),
including each part's `raw` wire item. Events encode one way, as
`{"type": "<snake_name>", ...fields}`.
"""
from __future__ import annotations

import dataclasses
import re
from typing import Any

from .llmhub.types import Image, Media, Message, Part, Reasoning, Text, ToolCall, ToolResult

_PARTS: dict[str, type] = {"image": Image, "text": Text, "reasoning": Reasoning, "tool_call": ToolCall, "tool_result": ToolResult}
_NAMES = {cls: name for name, cls in _PARTS.items()}


def snake(name: str) -> str:
    return re.sub(r"(?<!^)(?=[A-Z])", "_", name).lower()


def to_json(value: Any) -> Any:
    """Dataclasses become dicts with a `type` tag; everything else passes through."""
    if isinstance(value, Media):  # the bytes (data_url) never leave the provider layer
        return {"artifact": value.artifact, "mime": value.mime, "name": value.name}
    if isinstance(value, Image):
        if value.artifact is not None:  # a stored image: the reference, never its bytes
            return {"type": "image", "name": value.name, "artifact": value.artifact, "mime": value.mime}
        return {"type": "image", "data_url": value.data_url, "name": value.name}
    if isinstance(value, Text):
        # Keep the existing shape for ordinary text; only a collapsed paste adds the flag.
        out = {"type": "text", "text": value.text, "origin": value.origin, "raw": value.raw}
        if value.collapsed:
            out["collapsed"] = True
        if value.label is not None:
            out["label"] = value.label
        return out
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        name = _NAMES.get(type(value)) or snake(type(value).__name__)
        return {"type": name, **{f.name: to_json(getattr(value, f.name)) for f in dataclasses.fields(value)}}
    if isinstance(value, (list, tuple)):
        return [to_json(v) for v in value]
    if isinstance(value, dict):
        return {k: to_json(v) for k, v in value.items()}
    return value


def part_from_json(data: dict[str, Any]) -> Part:
    fields = {k: v for k, v in data.items() if k != "type"}
    if data["type"] == "tool_result":
        fields["media"] = tuple(Media(**m) for m in fields.get("media") or ())
    return _PARTS[data["type"]](**fields)


def message_to_json(message: Message) -> dict[str, Any]:
    return {"role": message.role, "parts": [to_json(p) for p in message.parts]}


def message_from_json(data: dict[str, Any]) -> Message:
    return Message(data["role"], tuple(part_from_json(p) for p in data["parts"]))
