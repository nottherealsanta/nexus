"""Checkpointed diagnostic output of an unfinished request; never model context."""
from __future__ import annotations

import copy
from collections.abc import Callable
from dataclasses import dataclass
from typing import Any

EPHEMERAL = frozenset({"text_delta", "reasoning_delta", "tool_call_started", "tool_args_delta", "request_speed"})
PART_EVENTS = (EPHEMERAL - {"request_speed"}) | {"part_done"}
LIVE_SPEED_INTERVAL = 1.0
MIN_SPEED_WINDOW = 0.05
FALLBACK_TPS = 3000.0
HIDDEN_REASONING_RATIO = 0.5


@dataclass(frozen=True, slots=True)
class RequestSpeed:
    request_id: str
    tokens_per_sec: float | None
    estimated: bool


class SpeedMeter:
    """One attempt's output-speed window: first generated delta to Done, with fallbacks."""

    def __init__(self, clock: Callable[[], float]) -> None:
        self.clock = clock
        self.reset()

    def reset(self) -> None:
        self.first_output_at: float | None = None
        self._last_emit_at: float | None = None
        self._chars = 0
        self._reasoning_chars = 0
        self._request_started_at: float | None = None
        self._attempt_started_at: float | None = None
        self._wire_started_at: float | None = None

    def start_request(self) -> None:
        now = self.clock()
        self.reset()
        self._request_started_at = self._attempt_started_at = now

    def start_attempt(self) -> None:
        now = self.clock()
        self.first_output_at = None
        self._last_emit_at = None
        self._chars = 0
        self._reasoning_chars = 0
        self._wire_started_at = None
        self._attempt_started_at = now

    def note_wire_start(self) -> None:
        self._wire_started_at = self.clock()

    def delta(self, chars: int, *, reasoning: bool = False) -> float | None:
        """Record a generated delta; return `now` when a live estimate is due."""
        now = self.clock()
        if self.first_output_at is None:
            self.first_output_at = now
            self._last_emit_at = now
        self._chars += chars
        if reasoning:
            self._reasoning_chars += chars
        if self._last_emit_at is not None and now - self._last_emit_at >= LIVE_SPEED_INTERVAL:
            self._last_emit_at = now
            return now
        return None

    def estimate(self, now: float) -> float | None:
        if self.first_output_at is None:
            return None
        elapsed = now - self.first_output_at
        if elapsed <= 0:
            return None
        return self._chars / 4 / elapsed

    def _fallback_start(self) -> float | None:
        if self._wire_started_at is not None:
            return self._wire_started_at
        if self._attempt_started_at is not None:
            return self._attempt_started_at
        return self._request_started_at

    def exact(self, output_tokens: int | None, now: float, reasoning_tokens: int = 0) -> float | None:
        if output_tokens is None:
            return None
        first_elapsed = None if self.first_output_at is None else now - self.first_output_at
        hidden = (reasoning_tokens > 0
                  and self._reasoning_chars / 4 < HIDDEN_REASONING_RATIO * reasoning_tokens)
        too_fast = first_elapsed is not None and (
            first_elapsed <= 0 or output_tokens / first_elapsed > FALLBACK_TPS)
        if first_elapsed is None or hidden or too_fast:
            start = self._fallback_start()
            if start is None:
                return None
            elapsed = now - start
        else:
            elapsed = first_elapsed
        if elapsed < MIN_SPEED_WINDOW:
            return None
        return output_tokens / elapsed


class LivePartial:
    def __init__(self, request_id: str) -> None:
        self.request_id = request_id
        self.seq = 0
        self.parts: list[dict[str, Any]] = []
        self.reasoning_seconds: float | None = None
        self.counts: dict[str, dict[str, int]] = {}

    def apply(self, data: dict[str, Any]) -> dict[str, Any]:
        """Fold one normalized event and attach its request/part identity."""
        kind = data["type"]
        self.seq += 1
        count = self.counts.setdefault(kind, {"count": 0, "chars": 0, "arg_chars": 0})
        count["count"] += 1
        count["chars"] += len(data.get("text", ""))
        count["arg_chars"] += len(data.get("delta", ""))
        if kind == "part_done":
            part = data["part"]
            i = next((i for i, p in enumerate(self.parts) if not p.get("done") and p["type"] == part["type"]
                      and (part["type"] != "tool_call" or p.get("id") == part["id"])), len(self.parts))
            final = {**part, "done": True}
            if i == len(self.parts):
                self.parts.append(final)
            else:
                self.parts[i] = final
        elif kind in ("text_delta", "reasoning_delta"):
            type_ = "text" if kind == "text_delta" else "reasoning"
            field = "text" if type_ == "text" else "summary"
            i = len(self.parts) - 1
            if i < 0 or self.parts[i]["type"] != type_ or self.parts[i].get("done"):
                i = len(self.parts)
                self.parts.append({"type": type_, field: "", "done": False})
            self.parts[i][field] += data["text"]
        else:
            ident = data["id"]
            i = next((i for i, p in enumerate(self.parts) if p["type"] == "tool_call" and p["id"] == ident), len(self.parts))
            if i == len(self.parts):
                self.parts.append({"type": "tool_call", "id": ident, "name": data.get("name", ""),
                                   "arguments": "", "done": False})
            if kind == "tool_args_delta":
                self.parts[i]["arguments"] += data["delta"]
        return {**data, "request_id": self.request_id, "seq": self.seq, "part_index": i}

    def json(self) -> dict[str, Any]:
        return copy.deepcopy({"request_id": self.request_id, "seq": self.seq, "parts": self.parts,
                              "reasoning_seconds": self.reasoning_seconds, "counts": self.counts,
                              "diagnostic_only": True})


def partial_summary(partial: dict[str, Any]) -> dict[str, Any]:
    parts: dict[str, int] = {}
    calls = []
    for p in partial.get("parts", []):
        if p.get("done"):
            parts[p["type"]] = parts.get(p["type"], 0) + 1
        if p["type"] == "tool_call":
            calls.append({"id": p["id"], "name": p["name"]})
    return {"counts": partial.get("counts", {}), "parts": parts, "tool_calls": calls[:50]}
