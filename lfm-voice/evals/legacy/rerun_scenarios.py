#!/usr/bin/env python3
"""Re-run scenarios 1, 2, 5, 6, 7 against an already-running LFM manager server.

Usage: lfm-voice/.venv/bin/python /tmp/voice-e2e/rerun_scenarios.py --port 7871
Writes returned PCM WAVs under /tmp/voice-e2e/rerun/<port>/turns and results to
/tmp/voice-e2e/rerun/<port>/results.json. Does not start or stop the server.
"""
import argparse
import json
from pathlib import Path

import run_live


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--port', type=int, required=True)
    ap.add_argument('--scenario', action='append',
                    choices=['social', 'knowledge', 'status', 'pending', 'filler'],
                    help='repeatable; default all five')
    args = ap.parse_args()
    run_live.ensure_special_wavs()
    run_live.prepare_wavs()
    run_live.PORT = args.port
    run_live.ADDRESS = f'127.0.0.1:{args.port}'
    redo = Path('/tmp/voice-e2e/rerun') / str(args.port)
    run_live.TURN_AUDIO = redo / 'turns'
    run_live.TURN_AUDIO.mkdir(parents=True, exist_ok=True)
    run_live.results = {'meta': {'port': args.port}, 'turns': [], 'runs': []}
    wanted = args.scenario or ['social', 'knowledge', 'status', 'pending', 'filler']
    funcs = {
        'social': run_live.scenario_social,
        'knowledge': run_live.scenario_knowledge,
        'status': run_live.scenario_status,
        'pending': run_live.scenario_pending,
        'filler': run_live.scenario_filler,
    }
    for name in wanted:
        funcs[name]()
    (redo / 'results.json').write_text(json.dumps(run_live.results, indent=2))
    print('WROTE', redo / 'results.json')


if __name__ == '__main__':
    main()
