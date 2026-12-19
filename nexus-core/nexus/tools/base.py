"""Tool shape and the shared workspace path check.

A tool is a `ToolSpec` (the schema and description sent with the request) and an
async `run(args, ctx)` that returns text or raises `ToolError`. The spec is the
only place a tool is described: the system prompt does not repeat it, so a
disabled tool is never described anywhere the model can see. Every output is
bounded, and any clipping is stated in the output itself.
"""
from __future__ import annotations

import asyncio
import os
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Self

from ..llmhub.types import Media, ToolCall, ToolSpec

MAX_OUTPUT_CHARS = 30_000


@dataclass(frozen=True, slots=True)
class StoredRef:
    """Where `Kernels.store_output` kept a text: `expr` is the Python expression that reads it in the kernel."""

    key: str
    expr: str
    chars: int


class ToolError(Exception):
    """A failure reported back to the model as an error result."""


class ToolOutput(str):
    """A tool's text plus images it returned (`Media`). Still a `str`, so anything that only wants text, such as a
    code cell, a hook or a clip, treats it as one; the loop sends `media` along with the result."""

    shell: dict[str, Any] | None
    media: tuple[Media, ...]
    diff: str | None  # a unified diff for clients and the inspector only; never sent to the model

    def __new__(cls, text: str, media: tuple[Media, ...] = (), diff: str | None = None,
                *, shell: dict[str, Any] | None = None) -> Self:
        self = super().__new__(cls, text)
        self.shell = shell
        self.media = media
        self.diff = diff
        return self


@dataclass(frozen=True, slots=True)
class ToolContext:
    workspace: Path
    call_id: str | None = None  # the model's tool call id, for tools that record it
    file_lock: asyncio.Lock | None = None  # serializes file mutations; None outside a session
    model_visible: bool = True  # False for calls retained inside a code kernel
    cwd_changed: bool = False  # the session moved; report absolute paths and bash's cwd
    save_media: Callable[[bytes, str, str], str] | None = None  # (bytes, mime, name) -> artifact id; None outside a session
    execute: Callable[[ToolCall, dict[str, Any], ToolContext], Awaitable[str]] | None = None
    store_output: Callable[[str, str], Awaitable[StoredRef | None]] | None = None  # (key, text); None outside a session


@dataclass(frozen=True, slots=True)
class Tool:
    spec: ToolSpec
    run: Callable[[dict[str, Any], ToolContext], Awaitable[str]]


def arguments(args: dict[str, Any], keys: str, **aliases: str) -> dict[str, Any]:
    result = args.copy()
    for alias, key in aliases.items():
        if alias in result:
            if key in result:
                raise ToolError(f"use only one of {key} and {alias}")
            result[key] = result.pop(alias)
    if extra := result.keys() - set(keys.split()):
        raise ToolError(f"unknown arguments: {', '.join(sorted(extra))}; accepted keys are {keys}")
    return result


def resolve(ctx: ToolContext, path: Any, *, outside: bool = False) -> Path:
    """A path inside the workspace; relative paths are relative to it. `outside` allows any path (reads only)."""
    if not isinstance(path, str) or not path:
        raise ToolError("path must be a non-empty string")
    root = ctx.workspace.resolve()
    target = (root / path).resolve()
    if not outside and target != root and root not in target.parents:
        for raw in ("/tmp", os.environ.get("TMPDIR")):
            if raw and Path(raw).is_absolute():
                scratch = Path(raw).resolve()
                if scratch.parent != scratch and scratch in target.parents:
                    return target
        raise ToolError(f"{path} is outside the workspace {root}; use change_session_directory or worktree, "
                        "or use /tmp or $TMPDIR for scratch files")
    return target


MAX_PATCH_CHARS = 1_000_000


def clip(text: str, limit: int = MAX_OUTPUT_CHARS) -> str:
    if len(text) <= limit:
        return text
    head = text[: limit // 2]
    tail = text[-limit // 2 :]
    return f"{head}\n[… clipped {len(text) - limit} of {len(text)} characters …]\n{tail}"

