"""Replay the recorded session with the server's opening + last-three heard history.

A/B/C select the original, previous and current chat prompts. Interrupted turns
are generated for comparison, but not added to history, as in the session log.
JSON lines include raw routing, parsed calls, ASR, matching and actual reply.
"""
from collections import deque
import json
import sys
from threading import Event

from router_probe import ROOT, load_wav
import mlx.core as mx
import lfm_voice.server as live_voice
from lfm_voice.demo_tools import DemoTools, matches_request, parse_calls

ORIGINAL = """Respond with interleaved text and audio.

You're a friendly local voice assistant. Lead with the answer and keep it brief unless asked for detail. Use conversation context for follow-ups. If the request is unclear, ask one short question. If you only hear a hesitation, leave room for the speaker to continue. You can't control real devices or access live weather. Never claim an action succeeded unless the app reports a result."""
PREVIOUS = """Respond with interleaved text and audio.

You're a friendly local voice assistant. Lead with the answer and keep it brief unless asked for detail. Use conversation context for follow-ups. If the request is unclear, ask one short question. If you only hear a hesitation, leave room for the speaker to continue. The app can simulate lights and provide a fictional demo forecast, but you can't control real devices or access live weather. Never claim an action succeeded unless the app reports a result."""


def main():
    variant = sys.argv[1]
    live_voice.CHAT_SYSTEM = {'A': ORIGINAL, 'B': PREVIOUS, 'C': live_voice.CHAT_SYSTEM}[variant]
    mx.set_cache_limit(256 * 1024**2)
    engine = live_voice.VoiceModel()
    demo = DemoTools()
    cancelled = Event()
    user = {'role': 'user', 'content': [{'type': 'audio'}]}
    session = json.loads((ROOT / 'sessions/terminal-20261216-110504.json').read_text())
    acknowledged = {e['turn'] for e in session['events'] if e.get('event') == 'heard'}
    opening = None
    recent = deque(maxlen=3)
    stream = engine.stream_reply
    for turn in range(1, 16):
        audio = load_wav(ROOT / f'sessions/20261216-110504/turn{turn:02}.wav')
        heard, _ = stream([{'role': 'system', 'content': 'Perform ASR in English.'}, user],
                          [audio], cancelled, lambda _: None, mode='text', max_tokens=128)
        previous = ([opening] if opening is not None else []) + list(recent)
        captured = []

        def capture(messages, clips, cancel, emit, **kwargs):
            result = stream(messages, clips, cancel, emit, **kwargs)
            if kwargs.get('tools') is not None:
                captured.append(result[0])
            return result

        engine.stream_reply = capture
        events = []
        reply = engine.reply(audio, previous, cancelled,
                             lambda e: events.append(e) if isinstance(e, dict) and e.get('type') == 'tool' else None,
                             demo)
        engine.stream_reply = stream
        raw = captured[0]
        calls = parse_calls(raw) if '<tool_call>' in raw else []
        print(json.dumps({'variant': variant, 'turn': turn, 'heard': heard, 'router': raw,
                          'calls': calls, 'matches': [matches_request(c, heard) for c in calls],
                          'reply': reply, 'events': events, 'acknowledged': turn in acknowledged}), flush=True)
        if opening is None:
            opening = (audio, reply if turn in acknowledged else None)
        elif turn in acknowledged:
            recent.append((audio, reply))


if __name__ == '__main__':
    main()
