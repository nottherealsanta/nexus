"""Streaming CPU ONNX VAD + Smart Turn worker.

Startup uses ``NEXUS_TURN_VAD_MODEL`` and ``NEXUS_TURN_SMART_MODEL`` (or
``--vad-model PATH --smart-turn-model PATH``), both verified local file paths
provided by Rust; no HF/cache access or downloads occur. Stdin requests are JSON
header lines ``{"samples":N}`` followed by N little-endian float32 mono samples
at 16 kHz (1..960000). ``{"reset":true}`` resets detector state and replies
``{"reset":true}``. Each event reply is a JSON header line. ``SpeechStarted``
has ``{"event":"speech_started","t":seconds}``; progress/paused events and
turn-ended events additionally carry ``"samples":N`` and are followed by N
little-endian float32 utterance samples. End events include ``p_complete`` and
``reason``. Startup emits ``{"ready":true}`` after both models load. Each request
ends with exactly one ``{"done":true}`` line after its zero or more event frames
(reset requests return their reset reply then the terminator); the done line also
carries ``"speech_prob"`` and ``"in_speech"`` for the current detector state. Invalid headers,
lengths and truncated payloads reply ``{"error":"bad_request","message":...}``;
model/runtime failures reply ``model_failed`` and terminate. EOF exits, and a
parent-PID watchdog handles abrupt Rust-parent death. HF is offline.
"""
from __future__ import annotations

import argparse, json, os, sys
from pathlib import Path
import numpy as np
from ._runtime import offline_environment, parent_watchdog
from .turn_detector import SpeechPaused, SpeechProgress, SpeechStarted, TurnDetector, TurnModels



def _session(path: Path):
    if not path.is_file(): raise FileNotFoundError(f"verified model file missing: {path}")
    import onnxruntime as ort
    opts=ort.SessionOptions(); opts.execution_mode=ort.ExecutionMode.ORT_SEQUENTIAL
    opts.inter_op_num_threads=1; opts.graph_optimization_level=ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return ort.InferenceSession(str(path),sess_options=opts,providers=["CPUExecutionProvider"])


def _wire(event):
    """`(reply, audio)` of one detector event."""
    if isinstance(event,SpeechStarted): return {'event':'speech_started','t':event.t},None
    if isinstance(event,SpeechProgress): return {'event':'speech_progress','t':event.t},event.audio
    if isinstance(event,SpeechPaused): return {'event':'speech_paused','t':event.t},event.audio
    return {'event':'turn_ended','t':event.t,'p_complete':event.p_complete,'reason':event.reason},event.audio


def _args():
    p=argparse.ArgumentParser(); p.add_argument('--vad-model',default=os.getenv('NEXUS_TURN_VAD_MODEL'))
    p.add_argument('--smart-turn-model',default=os.getenv('NEXUS_TURN_SMART_MODEL'))
    p.add_argument('--max-pause-ms',type=int,default=1200); return p.parse_args()

def _reply(out,obj,audio=None):
    if audio is not None: obj['samples']=len(audio)
    out.write(json.dumps(obj,separators=(',',':')).encode()+b'\n')
    if audio is not None: out.write(np.asarray(audio,dtype='<f4').tobytes())
    out.flush()
def _serve():
    a=_args(); offline_environment(); parent_watchdog(); out=sys.stdout.buffer; sys.stdout=sys.stderr
    try:
        if not a.vad_model or not a.smart_turn_model: raise FileNotFoundError('verified turn model paths are required')
        detector=TurnDetector(TurnModels(_session(Path(a.vad_model)),_session(Path(a.smart_turn_model))),max_pause_ms=a.max_pause_ms)
    except BaseException as e:
        _reply(out,{'error':'model_failed','message':' '.join(str(e).split())[:300]}); return 1
    _reply(out,{'ready':True})
    for line in sys.stdin.buffer:
        try: req=json.loads(line)
        except (TypeError,ValueError): _reply(out,{'error':'bad_request','message':'invalid request header'}); _reply(out,{'done':True}); continue
        if not isinstance(req,dict): _reply(out,{'error':'bad_request','message':'invalid request header'}); _reply(out,{'done':True}); continue
        if req.get('reset') is True:
            detector.reset(); _reply(out,{'reset':True})
            _reply(out,{'done':True,'speech_prob':detector.speech_prob,'in_speech':detector.in_speech}); continue
        n=req.get('samples')
        if not isinstance(n,int) or isinstance(n,bool) or not 0<n<=960000: _reply(out,{'error':'bad_request','message':'invalid sample count'}); _reply(out,{'done':True}); continue
        data=sys.stdin.buffer.read(n*4)
        if len(data)!=n*4: _reply(out,{'error':'bad_request','message':'truncated sample payload'}); _reply(out,{'done':True}); break
        try:
            samples=np.frombuffer(data,dtype='<f4').astype(np.float32,copy=False)
            for event in detector.feed(samples):
                _reply(out,*_wire(event))
            _reply(out,{'done':True,'speech_prob':float(detector.speech_prob),'in_speech':detector.in_speech})
        except BaseException as e: _reply(out,{'error':'model_failed','message':' '.join(str(e).split())[:300]}); return 1
    return 0
if __name__=='__main__': raise SystemExit(_serve())
