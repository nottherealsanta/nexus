"""The agent loop (PLAN.md step 2): model → tool calls → results → model, until
the model stops calling tools.

The loop owns no storage. It starts from `messages` (earlier history) and
yields `MessageAdded` each time it appends a message, so the caller can save
it. `turn()` also yields every provider event unchanged plus the loop's own
events, so a client sees the wire traffic, the deltas, and each tool run in
order.
"""
from __future__ import annotations

import asyncio
import inspect
import json
import time
import uuid
from collections.abc import AsyncIterator, Awaitable, Callable
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Any

from .hooks import HookOutcome, HookRunner
from .llmhub import Provider
from .llmhub.auth import AuthError, CredentialError
from .llmhub.types import (
    Done,
    Event,
    Message,
    Part,
    PartDone,
    ProviderError,
    Request,
    Text,
    ToolCall,
    ToolResult,
    Usage,
    WireRequest,
    WireResponse,
)
from .retry import RetryPolicy, is_network
from .tools import DEFAULT_TOOLS, Tool, ToolContext, ToolError, ToolOutput

MAX_STEPS = 500
TOOL_BUDGET_STOP = "tool_budget"
HANDOFF_STOP = "handoff"
CONCURRENT_TOOLS = frozenset({"session", "fork"})  # child launches: siblings in one message start together

STEP_BUDGET_NOTICE = (
    "[Nexus notice: step budget] About 80% of this turn's step budget has been used. "
    "Finish the current task and verify the result with the remaining steps. "
    "If work remains, explain what is done and what still needs attention.")

TOOL_BUDGET_NOTICE = (
    "[Nexus notice: tool budget] About 80% of this turn's tool-call budget has been used (calls inside code cells "
    "count). Finish the most important checks, then write your report with what remains unverified.")

STEP_LIMIT_NOTICE = (
    "[Nexus notice: step limit] The maximum number of steps allowed for this turn has been reached. "
    "Tools are disabled until the next user message. Respond with text only; do not call any tool. "
    "Say that the step limit was reached, summarize what has been done so far, list any remaining "
    "tasks, and recommend what to do next.")
STEP_LIMIT_REFUSAL = "tools are disabled: the step limit for this turn was reached; reply with text only"


@dataclass(frozen=True, slots=True)
class StepStart:
    step: int


@dataclass(frozen=True, slots=True)
class ToolStart:
    call: ToolCall
    args: dict[str, Any] | None  # None when the arguments were not valid JSON


@dataclass(frozen=True, slots=True)
class ToolEnd:
    call: ToolCall
    result: ToolResult


@dataclass(frozen=True, slots=True)
class Notice:
    """A notice added to the context with structured Core metadata.

    `text` is exactly what the model receives; `metadata` is client-facing and
    never sent to the provider. Older notices are plain strings.
    """

    text: str
    metadata: dict[str, Any]


@dataclass(frozen=True, slots=True)
class MessageAdded:
    message: Message
    input_ids: tuple[str, ...] = ()
    notices: tuple[dict[str, Any], ...] = ()


def merge_steering(messages: list[Message]) -> Message:
    """One user message for steers delivered together, their text separated by newlines."""
    if len(messages) == 1:
        return messages[0]
    parts: list[Part] = []
    for message in messages:
        for part in message.parts:
            if isinstance(part, Text) and parts and isinstance(parts[-1], Text):
                previous = parts[-1]
                parts[-1] = Text(previous.text + "\n" + part.text)
            else:
                parts.append(part)
    return Message("user", tuple(parts))


@dataclass(frozen=True, slots=True)
class TurnEnd:
    stop: str
    steps: int


@dataclass(frozen=True, slots=True)
class NoUserMessage:
    """Explicit marker: this turn starts from the stored context and adds no user message.

    A manual continuation passes `NO_USER_MESSAGE` instead of text. It is not an
    empty string, so a blank prompt can never be mistaken for a continuation, and
    the loop has one path for both cases.
    """


NO_USER_MESSAGE = NoUserMessage()


@dataclass(frozen=True, slots=True)
class RetryScheduled:
    """A retryable pre-stream failure; the next attempt starts after `delay` seconds."""

    attempt: int          # the failed attempt
    next_attempt: int
    attempt_id: str       # identifies the next attempt for durable recording
    delay: float
    reason: str
    status: int | None = None
    retry_after: float | None = None
    max_attempts: int = 3
    phase: str = "retry"  # "waiting_network": the connection is down; waits are unbounded until it returns


@dataclass(frozen=True, slots=True)
class RetryStarted:
    """The next provider attempt is starting now."""

    attempt: int
    attempt_id: str


@dataclass(frozen=True, slots=True)
class RetryExhausted:
    """No further attempt fits the policy or budget."""

    attempts: int
    attempt_id: str
    reason: str
    status: int | None = None
    retry_after: float | None = None
    max_attempts: int = 3


@dataclass(frozen=True, slots=True)
class ModelFallback:
    previous: str
    model: str
    reason: str


@dataclass(frozen=True, slots=True)
class HookFired:
    """A command hook ran. An execution detail; only what it adds to context becomes a message."""

    hook: str
    event: str
    decision: str
    message: str = ""
    error: str = ""
    seconds: float = 0.0
    tool: str | None = None
    call_id: str | None = None


LoopEvent = (Event | StepStart | ToolStart | ToolEnd | MessageAdded | TurnEnd | RetryScheduled | RetryStarted
             | RetryExhausted | ModelFallback | HookFired)
TurnInput = str | Message | NoUserMessage
Approve = Callable[[ToolCall, dict[str, Any]], Awaitable[bool]]
Inbox = Callable[[], list[str | Notice]]  # notices to add (as a user message) before the next model call


def default_instructions(workspace: Path) -> str:
    return (
        "You are a coding agent working in a local workspace.\n"
        f"Workspace: {workspace}\n"
        f"Today: {datetime.now().astimezone().date().isoformat()}\n"
        "Tools: read (files, directories), bash (commands run in the workspace), "
        "edit (text replacement), patch (apply_patch), write (whole files), ask (questions to the user). "
        "Keep answers short and say what you changed."
    )


class Agent:
    def __init__(
        self,
        provider: Provider,
        *,
        model: str,
        workspace: Path,
        tools: tuple[Tool, ...] = DEFAULT_TOOLS,
        instructions: str | None = None,
        reasoning_effort: str | None = None,
        model_efforts: dict[str, str | None] | None = None,
        approve: Approve | None = None,
        max_steps: int = MAX_STEPS,
        messages: list[Message] | None = None,
        conversation_id: str | None = None,
        thread_id: str | None = None,
        inbox: Inbox | None = None,
        steering: Callable[[], list[tuple[str, Message]]] | None = None,
        refresh: Callable[[Any], None] | None = None,
        file_lock: asyncio.Lock | None = None,
        cwd_changed: bool = False,
        save_media: Callable[[bytes, str, str], str] | None = None,
        retry_policy: RetryPolicy | None = None,
        retry_clock: Callable[[], float] = time.monotonic,
        retry_sleep: Callable[[float], Awaitable[None]] = asyncio.sleep,
        retry_random: Callable[[], float] | None = None,
        hooks: HookRunner | None = None,
        turn_id: str | None = None,
        render: Callable[[Message], Message] | None = None,
        fallback_models: list[tuple[str, Provider, str]] | None = None,
        model_ref: str = "",
        max_tool_calls: int | None = None,
        max_tool_seconds: float | None = None,
        retain_tools_on_budget: bool = False,
        on_tool_attempt: Callable[[int], None] | None = None,
        publish_hook: Callable[[HookFired], None] | None = None,
        cache_dispatch: Callable[[Provider, Request, str], Awaitable[None]] | None = None,
        should_stop_for_handoff: Callable[[int | None], bool | Awaitable[bool]] | None = None,
        phase_timing: Callable[[str, float], None] | None = None,
        nested_tools: tuple[Tool, ...] = (),
    ) -> None:
        self.phase_timing = phase_timing
        self.hooks = hooks
        self.render: Callable[[Message], Message] | None = render  # fills tool images' bytes for the provider
        self.turn_id = turn_id
        self._hook_notes: list[str] = []
        self.provider = provider
        self.model = model
        self.model_ref = model_ref
        self.fallback_models = list(fallback_models or [])
        self._stream_received = False
        self.fallback_from: str | None = None  # the configured model while a fallback runs this turn
        self.workspace = workspace
        self.tools = {tool.spec.name: tool for tool in tools}
        # Kernel-only functions: resolvable by run_nested_tool alone, never sent to the provider.
        self.nested_tools = {tool.spec.name: tool for tool in nested_tools}
        self.instructions = instructions or default_instructions(workspace)
        self.reasoning_effort = reasoning_effort
        self.model_efforts = model_efforts or {}  # a fallback model runs with its own effort
        self.approve = approve
        self.max_steps = max_steps
        self.conversation_id = conversation_id or uuid.uuid4().hex
        self.thread_id = thread_id
        self.messages: list[Message] = list(messages or [])
        self.inbox = inbox
        self.steering = steering
        self.refresh = refresh
        self.file_lock = file_lock
        self.cwd_changed = cwd_changed
        self.save_media = save_media
        self.retry_policy = retry_policy or RetryPolicy()
        self._retry_clock = retry_clock
        self._retry_sleep = retry_sleep
        self._retry_random = retry_random
        self.max_tool_calls = max_tool_calls
        self.max_tool_seconds = max_tool_seconds
        self.retain_tools_on_budget = retain_tools_on_budget
        self.on_tool_attempt = on_tool_attempt
        self.publish_hook = publish_hook
        self.cache_dispatch = cache_dispatch
        self.should_stop_for_handoff = should_stop_for_handoff
        self._tool_calls = 0
        self._tool_deadline: float | None = None
        self._budget_notified = False
        self._tool_budget_notified = False
        self._nested_events: list[HookFired] = []

    def request(self) -> Request:
        # Forks keep the request prefix stable for providers that bind replay to tool schemas.
        # execute_tool still enforces the budget, including for nested calls.
        tools = tuple(tool.spec for tool in self.tools.values())
        return Request(
            model=self.model,
            instructions=self.instructions,
            messages=tuple(self.render(m) for m in self.messages) if self.render else tuple(self.messages),
            tools=tools if self.retain_tools_on_budget or not self._budget_error() else (),
            reasoning_effort=self.reasoning_effort,
            conversation_id=self.conversation_id,
            thread_id=self.thread_id,
        )

    def _add(self, message: Message, notices: tuple[dict[str, Any], ...] = ()) -> MessageAdded:
        self.messages.append(message)
        return MessageAdded(message, notices=notices)

    def _refresh(self) -> None:
        if self.refresh is None:
            return
        started = time.monotonic()
        self.refresh(self)
        if self.phase_timing is not None:
            self.phase_timing("refresh", time.monotonic() - started)

    async def _fire(self, event: str, *, tool: str | None = None, args: dict[str, Any] | None = None,
                    call_id: str | None = None, **extra: Any) -> tuple[list[HookOutcome], list[HookFired]]:
        if self.hooks is None or not self.hooks.has(event):
            return [], []
        if call_id is not None:
            extra["call_id"] = call_id
        started = time.monotonic()
        outcomes = await self.hooks.fire(event, tool=tool, args=args, turn_id=self.turn_id, **extra)
        if self.phase_timing is not None:
            self.phase_timing("hooks", time.monotonic() - started)
        fired = [HookFired(o.hook, o.event, o.decision, o.message, o.error, o.seconds, tool, call_id) for o in outcomes]
        for o in outcomes:
            if o.decision != "block":  # a block is reported where it acts (tool result, ended turn)
                for text in (o.message if o.decision == "warn" else "", o.context):
                    if text:
                        self._hook_notes.append(f"[hook {o.hook}] {text}")
        return outcomes, fired

    def _flush_notes(self) -> list[str]:
        notes, self._hook_notes = self._hook_notes, []
        return notes

    async def turn(self, user_text: TurnInput, *,
                   notices: tuple[dict[str, Any], ...] = ()) -> AsyncIterator[LoopEvent]:
        self._tool_calls = 0
        self._tool_deadline = time.monotonic() + self.max_tool_seconds if self.max_tool_seconds is not None else None
        self._budget_notified = False
        self._tool_budget_notified = False
        if not self.messages:
            _, fired = await self._fire("SessionStart")
            for event in fired:
                yield event
        if not isinstance(user_text, NoUserMessage):
            message = user_text if isinstance(user_text, Message) else Message("user", (Text(user_text),))
            yield self._add(message, notices)
            prompt = "\n".join(p.text for p in message.parts if isinstance(p, Text))
            outcomes, fired = await self._fire("UserPromptSubmit", prompt=prompt)
            for event in fired:
                yield event
            blocked = next((o for o in outcomes if o.decision == "block"), None)
            if blocked is not None:
                # The prompt stays in the context; the model is not called for it.
                yield self._add(Message("user", (Text(f"[hook {blocked.hook}] blocked this prompt: {blocked.message}"),)))
                yield TurnEnd("blocked", 0)
                return
        last_input_tokens: int | None = None
        for step in range(1, self.max_steps + 1):
            final = step == self.max_steps and self.max_steps > 1
            if self.refresh is not None:
                self._refresh()
            notices = [*(self.inbox() if self.inbox is not None else []), *self._flush_notes()]
            if self._budget_error() and not self._budget_notified:
                notices.append(self._budget_notice())
            if (self.max_tool_calls is not None and not self._tool_budget_notified
                    and (self.max_tool_calls * 4 + 4) // 5 <= self._tool_calls < self.max_tool_calls):
                self._tool_budget_notified = True
                notices.append(TOOL_BUDGET_NOTICE)
            if final:
                notices.append(STEP_LIMIT_NOTICE)
            elif step == max(2, (self.max_steps * 4 + 4) // 5):
                notices.append(STEP_BUDGET_NOTICE)
            if notices:
                meta = tuple(n.metadata for n in notices if isinstance(n, Notice))
                yield self._add(
                    Message("user", tuple(Text(n.text if isinstance(n, Notice) else n) for n in notices)),
                    meta,
                )
            steering = self.steering() if self.steering else []
            if steering:
                message = merge_steering([message for _, message in steering])
                self.messages.append(message)
                yield MessageAdded(message, tuple(input_id for input_id, _ in steering))
            yield StepStart(step)
            parts: list[Part] = []
            stop = "other"
            while True:
                try:
                    async for event in self._stream_with_retry():
                        if isinstance(event, PartDone):
                            parts.append(event.part)
                        elif isinstance(event, Done):
                            stop = event.stop
                        elif isinstance(event, Usage):
                            last_input_tokens = event.input_tokens
                        yield event
                    break
                except (ProviderError, AuthError, CredentialError) as error:
                    if self._stream_received or not self.fallback_models or (
                            isinstance(error, ProviderError) and is_network(error)):
                        raise  # a network failure never switches models: the connection is the problem, not the model
                    ref, provider, model = self.fallback_models.pop(0)
                    previous = self.model_ref
                    if self.fallback_from is None:
                        self.fallback_from = previous
                    self.provider, self.model, self.model_ref = provider, model, ref
                    if ref in self.model_efforts:
                        self.reasoning_effort = self.model_efforts[ref]
                    yield ModelFallback(previous, ref, str(error))
                    yield self._add(Message("user", (Text(
                        f"[Nexus notice: model fallback] {previous} failed before a response; "
                        f"continuing with {ref}."),)))
            yield self._add(Message("assistant", tuple(parts)))
            calls = [p for p in parts if isinstance(p, ToolCall)]
            if not calls:
                if self.steering and self.steering():
                    continue
                turn_stop = (TOOL_BUDGET_STOP if self.retain_tools_on_budget and self._budget_notified
                             else "max_steps" if final else stop)
                _, fired = await self._fire("TurnEnd", stop=stop, steps=step)
                for event in fired:
                    yield event
                if self._hook_notes:
                    yield self._add(Message("user", tuple(Text(n) for n in self._flush_notes())))
                yield TurnEnd(turn_stop, step)
                return
            done: dict[str, ToolResult] = {}
            pending: set[str] = set()
            tasks: list[asyncio.Task] = []
            queue: asyncio.Queue = asyncio.Queue()
            try:
                if not final and sum(c.name in CONCURRENT_TOOLS for c in calls) > 1:
                    # Sibling child launches start together; `wait` only holds the parent for the answers.
                    for call in calls:
                        if call.name in CONCURRENT_TOOLS:
                            if self.refresh is not None:
                                self._refresh()
                            args = _parse_args(call.arguments)
                            yield ToolStart(call, args)
                            pending.add(call.id)
                            tasks.append(asyncio.create_task(self._run_concurrent(call, args, queue)))
                for call in calls:
                    if call.id in pending or call.id in done:  # launched above; it may already have finished
                        continue
                    if self.refresh is not None:
                        self._refresh()
                    args = _parse_args(call.arguments)
                    yield ToolStart(call, args)
                    if final:
                        result = ToolResult(call.id, STEP_LIMIT_REFUSAL, is_error=True)
                        done[call.id] = result
                        yield ToolEnd(call, result)
                        continue
                    async for event in self.execute_tool(call, args):
                        if isinstance(event, ToolResult):
                            result = event
                        else:
                            yield event
                    for event in self._nested_events:
                        yield event
                    self._nested_events.clear()
                    done[call.id] = result
                    yield ToolEnd(call, result)
                    while not queue.empty():
                        settled = self._settle(queue.get_nowait(), pending, done)
                        if settled is not None:
                            yield settled
                while pending:
                    settled = self._settle(await queue.get(), pending, done)
                    if settled is not None:
                        yield settled
            finally:
                for task in tasks:
                    task.cancel()
                if tasks:
                    await asyncio.gather(*tasks, return_exceptions=True)
            results = [done[call.id] for call in calls]
            yield self._add(Message("tool", tuple(results)))
            if self.should_stop_for_handoff is not None:
                should_stop = self.should_stop_for_handoff(last_input_tokens)
                if inspect.isawaitable(should_stop):
                    should_stop = await should_stop
                if should_stop:
                    _, fired = await self._fire("TurnEnd", stop=HANDOFF_STOP, steps=step)
                    for event in fired:
                        yield event
                    if self._hook_notes:
                        yield self._add(Message("user", tuple(Text(n) for n in self._flush_notes())))
                    yield TurnEnd(HANDOFF_STOP, step)
                    return
        yield TurnEnd(TOOL_BUDGET_STOP if self.retain_tools_on_budget and self._budget_notified else "max_steps",
                      self.max_steps)

    async def _run_concurrent(self, call: ToolCall, args: dict[str, Any] | None, queue: asyncio.Queue) -> None:
        """Run one tool call beside its siblings, handing its events to the turn through `queue`."""
        try:
            async for event in self.execute_tool(call, args):
                queue.put_nowait((call, event))
            queue.put_nowait((call, None))
        except Exception as exc:  # noqa: BLE001 - handed to the turn, which re-raises it in order
            queue.put_nowait((call, exc))

    @staticmethod
    def _settle(item: tuple[ToolCall, Any], pending: set[str], done: dict[str, ToolResult]) -> Event | None:
        call, event = item
        if isinstance(event, Exception):
            raise event
        if isinstance(event, ToolResult):
            done[call.id] = event
            return None
        if event is None:
            pending.discard(call.id)
            return ToolEnd(call, done[call.id])
        return event

    async def _stream_with_retry(self) -> AsyncIterator[Event | RetryScheduled | RetryStarted | RetryExhausted]:
        """One provider request, retried only before any response stream event.

        Wire traffic is emitted for every attempt. A previous attempt's request is
        visible in the event log even when it fails; the next attempt reuses the
        exact request built for this step (`self.request()` is unchanged until the
        assistant message is appended).
        """
        policy = self.retry_policy
        self._stream_received = False
        request = self.request()  # freeze model, tools and context across backoff
        started = self._retry_clock()
        failed = 0
        while True:
            failed += 1
            received = False
            try:
                if self.cache_dispatch is not None:
                    # Every real attempt re-arms the session's cache warmer from this frozen request.
                    await self.cache_dispatch(self.provider, request, self.model_ref)
                async for event in self.provider.stream(request):
                    if not isinstance(event, (WireRequest, WireResponse)):
                        received = True
                        self._stream_received = True
                    yield event
                return
            except ProviderError as error:
                if not received and policy.retryable(error) and is_network(error):
                    # Wait for the network on the same model; only an interrupt (cancellation) ends this.
                    delay = policy.network_delay(failed, rng=self._retry_random)
                    attempt_id = f"att_{uuid.uuid4().hex[:12]}"
                    yield RetryScheduled(failed, failed + 1, attempt_id, delay, str(error), None, None,
                                         policy.max_attempts, "waiting_network")
                    await self._retry_sleep(delay)
                    yield RetryStarted(failed + 1, attempt_id)
                    continue
                remaining = policy.max_elapsed - (self._retry_clock() - started)
                can_retry = not received and policy.retryable(error)
                delay = policy.delay(
                    failed, retry_after=error.retry_after, remaining=remaining, rng=self._retry_random) \
                    if can_retry else None
                if delay is None:
                    if not received and policy.max_attempts > 1 and policy.retryable(error):
                        yield RetryExhausted(failed, f"att_{uuid.uuid4().hex[:12]}", str(error),
                                             error.status, error.retry_after, policy.max_attempts)
                    raise
                next_attempt = failed + 1
                attempt_id = f"att_{uuid.uuid4().hex[:12]}"
                yield RetryScheduled(failed, next_attempt, attempt_id, delay, str(error),
                                     error.status, error.retry_after, policy.max_attempts)
                await self._retry_sleep(delay)
                if self._retry_clock() - started > policy.max_elapsed:
                    yield RetryExhausted(failed, attempt_id, str(error),
                                         error.status, error.retry_after, policy.max_attempts)
                    raise
                yield RetryStarted(next_attempt, attempt_id)

    def _budget_error(self) -> str | None:
        if self.max_tool_calls is not None and self._tool_calls >= self.max_tool_calls:
            return f"the {self.max_tool_calls}-call tool budget is exhausted"
        if self._tool_deadline is not None and time.monotonic() >= self._tool_deadline:
            return "the tool time budget is exhausted"
        return None

    def _budget_notice(self) -> str:
        self._budget_notified = True
        return (f"[Nexus notice: tool budget] {self._budget_error()}. Tools are disabled for this turn. "
                "Reply with an honest partial report: what you checked, what you found, and what remains unverified."
                + (" Answer now without calling any more tools." if self.retain_tools_on_budget else ""))

    async def execute_tool(self, call: ToolCall, args: dict[str, Any] | None,
                           ctx: ToolContext | None = None,
                           *, nested: bool = False) -> AsyncIterator[HookFired | ToolResult]:
        error = self._budget_error()
        if error:
            yield ToolResult(call.id, f"refused: {error}; answer now without tools", is_error=True)
            return
        self._tool_calls += 1
        if self.on_tool_attempt:
            self.on_tool_attempt(self._tool_calls)
        async for event in self._execute_tool(call, args, ctx, nested):
            yield event

    def _remaining_tool_seconds(self) -> float | None:
        return max(0, self._tool_deadline - time.monotonic()) if self._tool_deadline is not None else None

    async def _execute_tool(self, call: ToolCall, args: dict[str, Any] | None,
                            ctx: ToolContext | None, nested: bool) -> AsyncIterator[HookFired | ToolResult]:
        result = None
        known = self._tool(call.name, nested) is not None
        if args is not None and known:
            try:
                async with asyncio.timeout(self._remaining_tool_seconds()):
                    outcomes, fired = await self._fire("PreToolUse", tool=call.name, args=args, call_id=call.id)
            except TimeoutError:
                yield ToolResult(call.id, "the tool time budget expired before execution; this tool did not run", is_error=True)
                return
            for event in fired:
                yield event
            for outcome in outcomes:
                if outcome.decision == "block":
                    result = ToolResult(call.id, f"blocked by hook {outcome.hook}: {outcome.message or 'no reason given'}", is_error=True)
                elif outcome.decision == "modify" and outcome.tool_input is not None:
                    args = outcome.tool_input
                    self._hook_notes.append(
                        f"[hook {outcome.hook}] changed the input of the {call.name} call {call.id} to "
                        f"{json.dumps(args, ensure_ascii=False)}")
        if result is None:
            try:
                async with asyncio.timeout(self._remaining_tool_seconds()):
                    result = await self._run(call, args, ctx, nested)
            except TimeoutError:
                result = ToolResult(call.id, "the tool time budget expired; execution was cancelled but effects may already exist; "
                                    "do not blindly retry; report partial findings", is_error=True)
        yield result
        if args is not None and known:
            try:
                async with asyncio.timeout(self._remaining_tool_seconds()):
                    _, fired = await self._fire("PostToolUse", tool=call.name, args=args, call_id=call.id,
                                                tool_result=result.output, is_error=result.is_error)
                for event in fired:
                    yield event
            except TimeoutError:
                self._hook_notes.append(f"[Nexus notice: post-tool hook] The time budget expired after `{call.name}` "
                                        f"({call.id}); its completed result is preserved. Post-processing is incomplete.")

    def _tool(self, name: str, nested: bool) -> Tool | None:
        return self.tools.get(name) or (self.nested_tools.get(name) if nested else None)

    async def run_nested_tool(self, call: ToolCall, args: dict[str, Any], ctx: ToolContext) -> str:
        result = None
        try:
            async for event in self.execute_tool(call, args, ctx, nested=True):
                if isinstance(event, HookFired):
                    if self.publish_hook is not None:
                        self.publish_hook(event)
                    else:
                        self._nested_events.append(event)
                else:
                    result = event
        except asyncio.CancelledError:
            if result is None:
                raise
            # A cancelled post-hook cannot turn a completed external effect into an unknown result.
            self._hook_notes.append(f"[Nexus notice: post-tool hook] Post-processing of {call.id} was interrupted; "
                                    "its completed nested result is preserved.")
        if result is None:
            raise ToolError("nested tool returned no result")
        if result.is_error:
            raise ToolError(result.output)
        if result.raw and "shell" in result.raw:
            return ToolOutput(result.output, shell=result.raw["shell"])
        return result.output

    async def _run(self, call: ToolCall, args: dict[str, Any] | None,
                   ctx: ToolContext | None = None, nested: bool = False) -> ToolResult:
        tool = self._tool(call.name, nested)
        if tool is None:
            return ToolResult(call.id, f"unknown tool {call.name!r}", is_error=True)
        if args is None:
            return ToolResult(call.id, "arguments were not a JSON object", is_error=True)
        if self.approve is not None:
            try:
                if not await self.approve(call, args):
                    return ToolResult(call.id, "the user declined this tool call", is_error=True)
            except ToolError as exc:  # refused by a permission rule
                return ToolResult(call.id, str(exc), is_error=True)
        try:
            output = await tool.run(args, ctx or ToolContext(
                self.workspace, call.id, file_lock=self.file_lock, cwd_changed=self.cwd_changed,
                save_media=self.save_media, execute=self.run_nested_tool))
            return ToolResult(call.id, str(output), media=getattr(output, "media", ()),
                              diff=getattr(output, "diff", None),
                              raw={"shell": output.shell} if isinstance(output, ToolOutput) and output.shell else None)
        except ToolError as exc:
            return ToolResult(call.id, str(exc), is_error=True)
        except (OSError, ValueError, TypeError, KeyError, UnicodeError) as exc:
            return ToolResult(call.id, f"{type(exc).__name__}: {exc}", is_error=True)


def _parse_args(text: str) -> dict[str, Any] | None:
    try:
        value = json.loads(text or "{}")
    except json.JSONDecodeError:
        return None
    return value if isinstance(value, dict) else None
