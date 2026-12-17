"""Model-free checks for interruption handling: played_ms mapping, classifier, partial history, long-form."""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from lfm_voice.interrupts import (  # noqa: E402
    BACKCHANNEL,
    NEXUS,
    NOISE,
    REDIRECT,
    RESUME,
    SIDE_QUESTION,
    STOP,
    ChunkLog,
    bridge_text,
    classify_interruption,
    filter_resumed_text,
    history_content,
    is_stale,
    late_intro,
    make_partial,
    push_resumable,
    rule_kind,
    top_resumable,
    pop_resumable,
    update_partial,
)
from lfm_voice.manager_tools import is_longform_request, is_silent_transcript  # noqa: E402


def test_chunk_log_played_ms():
    log = ChunkLog(1000)  # 1 sample per ms for easy arithmetic
    log.add("The lighthouse stood on the rock.", 0, 1000)
    log.add("Its keeper was called Thomas.", 1000, 2000)
    log.add("Every night he lit the lamp.", 2000, 3000)
    assert log.total_ms == 3000
    early = log.split(0)
    assert not early.estimated
    assert early.heard_text == "" and early.cut_words_heard == 0
    assert early.unheard_text == "The lighthouse stood on the rock. Its keeper was called Thomas. Every night he lit the lamp."
    middle = log.split(1500)
    assert middle.heard_text == "The lighthouse stood on the rock."
    assert middle.cut_sentence == "Its keeper was called Thomas."
    assert 0 < middle.cut_words_heard < middle.cut_words_total
    assert middle.unheard_text == "Its keeper was called Thomas. Every night he lit the lamp."
    late = log.split(2500)
    assert late.heard_text == "The lighthouse stood on the rock. Its keeper was called Thomas."
    assert late.unheard_text == "Every night he lit the lamp."
    done = log.split(3500)
    assert done.unheard_text == ""
    estimated = log.split(None, started_at=100.0, now=101.5)
    assert estimated.estimated and estimated.played_ms == 1500.0
    estimated2 = log.split(None, started_at=100.0, now=110.0)
    assert estimated2.estimated and estimated2.played_ms == 3000.0


def test_partial_history_and_stack():
    log = ChunkLog(1000)
    log.add("One sentence here.", 0, 1000)
    log.add("Two sentence here.", 1000, 2000)
    log.add("Three sentence here.", 2000, 3000)
    split = log.split(1200)
    partial = make_partial(split, kind="chat", reply_kind="chat", longform=True)
    assert partial["interrupted"] and partial["heard_text"] == "One sentence here."
    assert partial["unheard_text"] == "Two sentence here. Three sentence here."
    text = history_content(partial)
    assert text.startswith("One sentence here.")
    assert "[interrupted here; not yet said: Two sentence here." in text
    long_partial = make_partial(split)
    long_partial["unheard_text"] = "x" * 500
    rendered = history_content(long_partial)
    assert len(rendered) < 380 and "..." not in rendered[-5:]
    update_partial(partial, log.split(2200))
    assert partial["heard_text"].endswith("Two sentence here.")
    assert partial["unheard_text"] == "Three sentence here."
    stack = []
    a, b, c = make_partial(split), make_partial(split), make_partial(split)
    push_resumable(stack, a)
    push_resumable(stack, b)
    push_resumable(stack, c)
    assert len(stack) == 2 and top_resumable(stack) is c
    assert pop_resumable(stack) is c and len(stack) == 1
    assert history_content("plain answer") == "plain answer"


def test_classifier():
    cases = {
        "Stop.": STOP, "Okay, enough.": STOP, "Never mind.": STOP, "shh": STOP,
        "be quiet": STOP, "That's enough, thanks.": STOP, "okay that's enough": STOP,
        "mm-hm": BACKCHANNEL, "yeah": BACKCHANNEL, "right": BACKCHANNEL, "okay": BACKCHANNEL,
        "hmm": NOISE, "uh": NOISE, "": NOISE, "...": NOISE,
        "go on": RESUME, "carry on": RESUME, "continue": RESUME, "where were you?": RESUME,
        "no, make it about a dragon": REDIRECT, "actually tell me about Rome": REDIRECT,
        "make it shorter": REDIRECT, "tell me about cats instead": REDIRECT,
        "wait, what's a lighthouse keeper called?": SIDE_QUESTION,
        "how old is it?": SIDE_QUESTION,
    }
    for heard, expected in cases.items():
        got = rule_kind(heard, speaking=True)
        assert got == expected, (heard, got, expected)
    assert rule_kind("yes", speaking=False, resume_pending=True) == RESUME
    assert rule_kind("yes", speaking=True, resume_pending=False) == BACKCHANNEL
    assert rule_kind("yeah", speaking=False, resume_pending=False) != BACKCHANNEL
    assert classify_interruption("start a session about it", has_tool_call=True) == NEXUS
    assert classify_interruption("what is it?", has_tool_call=False) == SIDE_QUESTION


def test_backchannel_and_silence_phrases():
    for text in ["Mm.", "Uh-huh.", "uh huh", "mhm", "mm-hmm", "mm hmm", "MM HM."]:
        assert is_silent_transcript(text), text
        assert rule_kind(text, speaking=True) == BACKCHANNEL, text
    assert is_silent_transcript("Huh?") is False
    assert rule_kind("Mm.", speaking=False) == NOISE


def test_resume_filters_and_bridge():
    heard = ["The lighthouse stood on the rock.", "Its keeper was called Thomas."]
    gen = "The lighthouse stood on the rock. Anyway, every night he lit the lamp. Every night he lit the lamp."
    out = filter_resumed_text(gen, heard)
    assert "lighthouse stood" not in out
    assert out.count("Every night he lit the lamp.") == 1
    assert bridge_text("Every night he lit the lamp.").startswith("Anyway,")
    assert bridge_text("Anyway, every night he lit the lamp.") == "Anyway, every night he lit the lamp."
    intro = late_intro("start a session about the flaky test in the nexus project and also run lint right now")
    assert intro.startswith("About ") and intro.endswith(": ")
    assert len(intro[len("About "):-2].split()) <= 8


def test_stale():
    import time
    now = time.monotonic()
    p = make_partial(ChunkLog(1000).split(0), created_at=now)
    assert not is_stale(p, now=now + 1, unrelated_turns=0)
    assert is_stale(p, now=now + 121, unrelated_turns=0)
    assert is_stale(p, now=now + 1, unrelated_turns=3)
    assert not is_stale(p, now=now + 1, unrelated_turns=2)


def test_longform_rule():
    for text in [
        "Tell me a long story about a lighthouse.",
        "Tell me a story about a fox.",
        "Explain how a car engine works in detail.",
        "Describe the Roman Empire in depth.",
        "Walk me through how a computer works step by step.",
        "Elaborate on how tides work.",
    ]:
        assert is_longform_request(text), text
    for text in ["What is the capital of Spain?", "Hi there.", "What time is it?", "Tell me a joke."]:
        assert not is_longform_request(text), text


if __name__ == "__main__":
    for name, fn in sorted(globals().items()):
        if name.startswith("test_"):
            fn()
            print("PASS", name)
    print("ALL PASS")
