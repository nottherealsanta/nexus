"""The recent tail a handoff carries verbatim alongside the summary (plan 89, W6.1).

The tail is selected from the end of the old session's live context in units: a
user message, or an assistant message together with all its tool results. Units
are added from the end while they fit the token budget and at most `max_turns`
turns are touched; a partial oldest turn is allowed (the summary precedes it). A
call is never separated from its result and a dangling call is never carried.
Reasoning parts are dropped from copied assistant messages.
"""
from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass

from .codec import message_to_json
from .counting import estimate_tokens
from .llmhub.types import Message, Reasoning, ToolCall, ToolResult


@dataclass(frozen=True)
class Tail:
    messages: tuple[Message, ...]
    turns: int  # turns touched; an incomplete oldest turn counts
    tokens: int
    omitted: str | None = None  # "disabled" | "oversized" | None
    partial: bool = False  # the oldest carried turn is missing its user message
    steps: int = 0  # assistant units carried


def _clean(message: Message) -> Message | None:
    if message.role != "assistant":
        return message
    if not any(isinstance(part, Reasoning) for part in message.parts):
        return message
    parts = tuple(part for part in message.parts if not isinstance(part, Reasoning))
    return Message(message.role, parts) if parts else None


def _units(messages: Sequence[Message]) -> list[tuple[int, list[Message]]]:
    units: list[tuple[int, list[Message]]] = []
    turn = 0
    index = 0
    while index < len(messages):
        message = messages[index]
        if message.role == "user":
            turn += 1
            units.append((turn, [message]))
            index += 1
            continue
        if message.role == "assistant":
            calls = {part.id for part in message.parts if isinstance(part, ToolCall)}
            following: list[Message] = []
            results: set[str] = set()
            cursor = index + 1
            while cursor < len(messages) and messages[cursor].role == "tool":
                tool_message = messages[cursor]
                following.append(tool_message)
                results.update(part.call_id for part in tool_message.parts if isinstance(part, ToolResult))
                cursor += 1
            if calls == results and (calls or not following):
                cleaned = [item for m in [message, *following] if (item := _clean(m)) is not None]
                if cleaned:
                    units.append((turn, cleaned))
                index = cursor
            else:
                index = max(cursor, index + 1)  # drop a dangling call and its partial results
            continue
        index += 1  # a stray tool result is not a unit
    return units


def select_tail(messages: Sequence[Message], *, max_turns: int, max_tokens: int) -> Tail:
    """Up to `max_turns` turns and `max_tokens` tokens of whole units from the end of `messages`."""
    if max_turns <= 0 or max_tokens <= 0:
        return Tail((), 0, 0, "disabled")
    units = _units(messages)
    chosen: list[tuple[int, list[Message]]] = []
    seen_turns: set[int] = set()
    tokens = 0
    for turn, unit in reversed(units):
        if turn not in seen_turns and len(seen_turns) >= max_turns:
            break
        unit_tokens = estimate_tokens([message_to_json(m) for m in unit])
        if tokens + unit_tokens > max_tokens:
            if not chosen:  # the very last unit alone exceeds the budget
                return Tail((), 0, unit_tokens, "oversized")
            break
        chosen.append((turn, unit))
        seen_turns.add(turn)
        tokens += unit_tokens
    ordered = list(reversed(chosen))
    copied = tuple(message for _, unit in ordered for message in unit)
    return Tail(
        copied,
        len(seen_turns),
        tokens,
        partial=bool(ordered) and ordered[0][1][0].role == "assistant",
        steps=sum(1 for _, unit in ordered if unit[0].role == "assistant"),
    )
