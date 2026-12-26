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

import argparse, json, os, struct, sys
from collections import deque
from pathlib import Path
from typing import Any
import numpy as np
from ._runtime import offline_environment, parent_watchdog

SAMPLE_RATE=16000; FRAME_SAMPLES=512; FRAME_SECONDS=FRAME_SAMPLES/SAMPLE_RATE
SMART_TURN_WINDOW=8*SAMPLE_RATE; RECHECK=.2


def _session(path: Path):
    if not path.is_file(): raise FileNotFoundError(f"verified model file missing: {path}")
    import onnxruntime as ort
    opts=ort.SessionOptions(); opts.execution_mode=ort.ExecutionMode.ORT_SEQUENTIAL
    opts.inter_op_num_threads=1; opts.graph_optimization_level=ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return ort.InferenceSession(str(path),sess_options=opts,providers=["CPUExecutionProvider"])


def _mel_filters():
    nfft=400; nmel=80
    def h2m(f):
        x=3*f/200; mask=f>=1000; x=np.asarray(x,dtype=np.float64)
        x[mask]=15+np.log(f[mask]/1000)*27/np.log(6.4); return x
    def m2h(m):
        x=200*m/3; mask=m>=15; x=np.asarray(x,dtype=np.float64)
        x[mask]=1000*np.exp(np.log(6.4)/27*(m[mask]-15)); return x
    points=m2h(np.linspace(float(h2m(np.array(0.))),float(h2m(np.array(8000.))),nmel+2))
    freqs=np.linspace(0,8000,nfft//2+1); diff=np.diff(points); slopes=points[None,:]-freqs[:,None]
    filt=np.maximum(0,np.minimum(-slopes[:,:-2]/diff[:-1],slopes[:,2:]/diff[1:]))
    filt*= (2/(points[2:nmel+2]-points[:nmel]))[None,:]
    return filt.astype(np.float32)
MELS=_mel_filters(); HANN=np.hanning(401)[:-1].astype(np.float32)

def _features(audio):
    x=np.asarray(audio,dtype=np.float32).reshape(-1)[-SMART_TURN_WINDOW:]
    if len(x)<SMART_TURN_WINDOW: x=np.pad(x,(SMART_TURN_WINDOW-len(x),0))
    x=(x-x.mean())/np.sqrt(x.var()+1e-7)
    x=np.pad(x,(200,200),mode="reflect")
    frames=np.lib.stride_tricks.sliding_window_view(x,400)[::160][:800].astype(np.float32)*HANN
    power=(np.abs(np.fft.rfft(frames,n=400,axis=1))**2).astype(np.float32).T
    logs=np.log10(np.maximum(MELS.T@power,1e-10)); logs=np.maximum(logs,logs.max()-8)
    return ((logs+4)/4).astype(np.float32)

class Detector:
    def __init__(self,vad,smart,**cfg):
        self.vad,self.smart=vad,smart
        self.vad_threshold=cfg.get('vad_threshold',.5); self.pause=cfg.get('pause_ms',200)/1000
        self.max_pause=cfg.get('max_pause_ms',1200)/1000; self.complete=cfg.get('complete_threshold',.5)
        self.progress=cfg.get('progress_ms',700)/1000; self.pre_frames=max(1,int(np.ceil(cfg.get('pre_roll_ms',300)/(FRAME_SECONDS*1000))))
        self.min_speech=cfg.get('min_speech_ms',150)/1000; self.reset()
    def reset(self):
        self.pending=np.zeros(0,np.float32); self.vad_state=np.zeros((2,1,128),np.float32); self.pre=deque(maxlen=self.pre_frames)
        self.audio=[]; self.elapsed=0.; self.prob=0.; self.phase='idle'; self.speech=0.; self.silence=0.; self.progressed=0.; self.next_check=0.
    def classify(self,a): return float(np.asarray(self.smart.run(None,{'input_features':_features(a)[None]} )[0]).reshape(-1)[0])
    def audio_now(self): return np.concatenate(self.audio).astype(np.float32,copy=True)
    def end(self):
        self.phase='idle'; self.audio=[]; self.pre.clear(); self.speech=self.silence=self.progressed=self.next_check=0.
    def feed(self,samples):
        b=np.concatenate((self.pending,samples)) if len(self.pending) else samples; off=0; events=[]
        while len(b)-off>=FRAME_SAMPLES:
            frame=np.array(b[off:off+FRAME_SAMPLES],np.float32,copy=True); off+=FRAME_SAMPLES
            out=self.vad.run(None,{'input':frame[None,:],'state':self.vad_state,'sr':np.array(SAMPLE_RATE,np.int64)})
            raw=float(np.asarray(out[0]).reshape(-1)[0]); self.vad_state=np.asarray(out[1],np.float32)
            self.prob=.5*raw+.5*self.prob; speaking=self.prob>=self.vad_threshold; self.elapsed+=FRAME_SECONDS; t=self.elapsed
            if self.phase=='idle':
                if not speaking: self.pre.append(frame); continue
                self.phase='candidate'; self.audio=list(self.pre)+[frame]; self.pre.append(frame); self.speech=FRAME_SECONDS
                if self.speech>=self.min_speech: self.phase='active'; self.progressed=0; self.pre.clear(); events.append({'event':'speech_started','t':t})
                continue
            if self.phase=='candidate':
                self.audio.append(frame); self.pre.append(frame)
                if speaking: self.speech+=FRAME_SECONDS; self.silence=0
                else: self.silence+=FRAME_SECONDS
                if self.speech>=self.min_speech:
                    self.phase='active'; self.progressed=self.silence=0; self.pre.clear(); events.append({'event':'speech_started','t':t})
                elif self.silence>=self.pause: self.end()
                continue
            self.audio.append(frame)
            if speaking:
                if self.phase=='paused': self.phase='active'
                self.silence=0; self.progressed+=FRAME_SECONDS
                if self.progressed>=self.progress: self.progressed=0; events.append({'event':'speech_progress','t':t,'audio':self.audio_now()})
                continue
            self.silence+=FRAME_SECONDS
            if self.phase=='active' and self.silence+1e-9<self.pause: continue
            if self.phase=='paused' and self.silence+1e-9<self.next_check: continue
            audio=self.audio_now(); score=self.classify(audio)
            if score>=self.complete or self.silence+1e-9>=self.max_pause:
                self.end(); events.append({'event':'turn_ended','t':t,'audio':audio,'p_complete':score,'reason':'smart_turn' if score>=self.complete else 'timeout'})
            elif self.phase=='active':
                self.phase='paused'; self.next_check=self.silence+RECHECK; events.append({'event':'speech_paused','t':t,'audio':audio})
            else: self.next_check+=RECHECK
        self.pending=np.array(b[off:],np.float32,copy=True); return events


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
        detector=Detector(_session(Path(a.vad_model)),_session(Path(a.smart_turn_model)),max_pause_ms=a.max_pause_ms)
    except BaseException as e:
        _reply(out,{'error':'model_failed','message':' '.join(str(e).split())[:300]}); return 1
    _reply(out,{'ready':True})
    for line in sys.stdin.buffer:
        try: req=json.loads(line)
        except (TypeError,ValueError): _reply(out,{'error':'bad_request','message':'invalid request header'}); _reply(out,{'done':True}); continue
        if not isinstance(req,dict): _reply(out,{'error':'bad_request','message':'invalid request header'}); _reply(out,{'done':True}); continue
        if req.get('reset') is True:
            detector.reset(); _reply(out,{'reset':True})
            _reply(out,{'done':True,'speech_prob':detector.prob,'in_speech':detector.prob>=detector.vad_threshold}); continue
        n=req.get('samples')
        if not isinstance(n,int) or isinstance(n,bool) or not 0<n<=960000: _reply(out,{'error':'bad_request','message':'invalid sample count'}); _reply(out,{'done':True}); continue
        data=sys.stdin.buffer.read(n*4)
        if len(data)!=n*4: _reply(out,{'error':'bad_request','message':'truncated sample payload'}); _reply(out,{'done':True}); break
        try:
            samples=np.frombuffer(data,dtype='<f4').astype(np.float32,copy=False)
            for event in detector.feed(samples):
                audio=event.pop('audio',None); _reply(out,event,audio)
            _reply(out,{'done':True,'speech_prob':float(detector.prob),'in_speech':bool(detector.prob>=detector.vad_threshold)})
        except BaseException as e: _reply(out,{'error':'model_failed','message':' '.join(str(e).split())[:300]}); return 1
    return 0
if __name__=='__main__': raise SystemExit(_serve())
