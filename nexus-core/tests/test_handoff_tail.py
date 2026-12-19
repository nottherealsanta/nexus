from nexus import handoff_tail
from nexus.llmhub.types import Message, Reasoning, Text, ToolCall, ToolResult


def _user(text: str) -> Message:
    return Message("user", (Text(text),))


def _assistant(text: str) -> Message:
    return Message("assistant", (Text(text),))


def test_tail_stops_at_three_complete_turns():
    messages = []
    for i in range(5):
        messages += [_user(f"question {i}"), _assistant(f"answer {i}")]
    tail = handoff_tail.select_tail(messages, max_turns=3, max_tokens=1_000_000)
    assert tail.omitted is None and tail.turns == 3 and not tail.partial and tail.steps == 3
    assert [m.parts[0].text for m in tail.messages] == [
        "question 2", "answer 2", "question 3", "answer 3", "question 4", "answer 4"]


def test_tail_stops_at_the_token_budget():
    messages = [_user("a" * 4000), _assistant("b" * 4000), _user("c" * 4000), _assistant("d" * 4000)]
    tail = handoff_tail.select_tail(messages, max_turns=3, max_tokens=2100)
    assert tail.omitted is None and tail.turns == 1
    assert [m.role for m in tail.messages] == ["user", "assistant"]
    assert tail.messages[0].parts[0].text == "c" * 4000
    assert tail.messages[1].parts[0].text == "d" * 4000
    assert 0 < tail.tokens <= 2100


def test_tail_never_splits_a_call_from_its_result_or_carries_a_dangling_call():
    call = Message("assistant", (ToolCall("c1", "read", "{}"), ToolCall("c2", "read", "{}")))
    results = Message("tool", (ToolResult("c1", "x" * 400), ToolResult("c2", "y" * 400)))
    messages = [_user("start"), _assistant("done"), _user("go"), call, results]
    tail = handoff_tail.select_tail(messages, max_turns=3, max_tokens=1_000_000)
    assert [m.role for m in tail.messages] == ["user", "assistant", "user", "assistant", "tool"]
    # A budget that fits only the results carries nothing rather than a broken pair.
    tight = handoff_tail.select_tail(messages[3:], max_turns=3, max_tokens=280)
    assert tight.messages == () and tight.omitted == "oversized"
    dangling = handoff_tail.select_tail([_user("go"), call], max_turns=3, max_tokens=1_000_000)
    assert dangling.messages == (_user("go"),)
    partial = handoff_tail.select_tail(
        [_user("go"), call, Message("tool", (ToolResult("c1", "x"),))], max_turns=3, max_tokens=1_000_000)
    assert partial.messages == (_user("go"),)


def test_oversized_last_unit_carries_nothing():
    messages = [_user("short"), _assistant("short"), _user("x" * 100_000)]
    tail = handoff_tail.select_tail(messages, max_turns=3, max_tokens=20_000)
    assert tail.messages == () and tail.omitted == "oversized" and tail.tokens > 20_000


def test_tail_drops_reasoning_but_keeps_text_calls_and_results():
    call = Message("assistant", (
        Reasoning("thinking hard", origin="claude", raw={"type": "thinking"}),
        Text("let me look"),
        ToolCall("c1", "read", '{"path": "x"}'),
    ))
    result = Message("tool", (ToolResult("c1", "contents"),))
    only_thinking = Message("assistant", (Reasoning("quiet"),))
    messages = [_user("go"), call, result, only_thinking, _user("next")]
    tail = handoff_tail.select_tail(messages, max_turns=3, max_tokens=1_000_000)
    assert [m.role for m in tail.messages] == ["user", "assistant", "tool", "user"]
    copied = tail.messages[1]
    assert not any(isinstance(p, Reasoning) for p in copied.parts)
    assert [type(p).__name__ for p in copied.parts] == ["Text", "ToolCall"]
    assert tail.messages[2].parts == (ToolResult("c1", "contents"),)


def test_long_single_turn_carries_its_recent_steps_without_splitting_pairs():
    messages = [_user("work")]
    for i in range(50):
        messages.append(Message("assistant", (ToolCall(f"c{i}", "bash", "{}"),)))
        messages.append(Message("tool", (ToolResult(f"c{i}", "x" * 1500),)))
    tail = handoff_tail.select_tail(messages, max_turns=3, max_tokens=4000)
    assert tail.omitted is None and tail.turns == 1 and tail.partial is True
    assert 0 < tail.steps < 50
    assert tail.tokens <= 4000
    assert len(tail.messages) == tail.steps * 2
    assert [m.role for m in tail.messages] == ["assistant", "tool"] * tail.steps
    assert tail.messages[0].parts[0].id == f"c{50 - tail.steps}"
    assert tail.messages[-1].parts[0].call_id == "c49"
    for assistant, tool in zip(tail.messages[::2], tail.messages[1::2]):
        assert isinstance(assistant.parts[0], ToolCall)
        assert isinstance(tool.parts[0], ToolResult)
        assert assistant.parts[0].id == tool.parts[0].call_id
    # Adding the step just before the tail would exceed the budget.
    older = handoff_tail.select_tail(messages, max_turns=3, max_tokens=4000 + 400)
    assert older.steps > tail.steps


def test_zero_disables_the_tail():
    messages = [_user("go"), _assistant("done")]
    assert handoff_tail.select_tail(messages, max_turns=0, max_tokens=20_000).omitted == "disabled"
    assert handoff_tail.select_tail(messages, max_turns=3, max_tokens=0).omitted == "disabled"
