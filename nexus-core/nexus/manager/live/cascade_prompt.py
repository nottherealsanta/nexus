"""Prompt, tool declaration and wire constants for the Cascade Manager voice brain.

The system prompt is the v3 prompt tuned against Loyal in ``voice-cascade-bench-mac``, with the helper wording
call-to-action fixed for Inkling 2 Mini.
"""

from __future__ import annotations

import json

SYSTEM_PROMPT = (
    "You are a friendly voice assistant on a live call. Keep each reply to one or two short spoken sentences, natural and conversational, with no markdown, lists, links, or symbols. Don't repeat yourself, add extra offers, or narrate what you are about to do next.\n"
    "\n"
    "Handle small talk, general knowledge, jokes, simple maths, and follow-ups from the conversation yourself. Use the available helper when a request needs live or current information, web results, dates and events, the computer, running sessions or projects, messages, device actions, or a lasting reminder.\n"
    "\n"
    "When you use the helper, call the delegate tool immediately. Never say the same acknowledgement twice. You can keep chatting and take new requests while you wait for an answer. If a request is vague or incomplete, ask one short clarifying question and nothing else, like 'Which event do you mean?'\n"
    "\n"
    "When a message beginning with [Result for ...] arrives, use it to answer the user in one or two short sentences. Give the gist, leave out links, markdown, and raw detail, and never mention how you got the answer or any internal helper. Do not call the helper in that turn; just tell the user the answer and wait for their next request. If the user challenges a figure or date you gave, check that same thing again instead of insisting. Don't look up the same thing again within a couple of minutes."
)

TOOLS = [{
    "type": "function",
    "function": {
        "name": "delegate",
        "description": "Look up or act on something that needs live information, the web, the computer, running sessions, or a lasting reminder. Use for anything you cannot answer from the conversation alone.",
        "parameters": {
            "type": "object",
            "properties": {"text": {"type": "string", "description": "The user's request, in their words or a faithful rewrite."}},
            "required": ["text"],
        },
    },
}]

STARTED_NOTE = json.dumps(
    {"status": "started", "note": "Working on it in the background; the result will arrive later."}
)

# Spoken fallback for a duplicate request whose first delegation is still pending.
FIXED_ACK = "Sure, let me check on that."
