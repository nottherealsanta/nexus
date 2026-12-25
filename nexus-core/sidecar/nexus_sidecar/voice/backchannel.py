"""Streaming CPU ONNX backchannel worker.

Rust supplies the verified local ONNX path in ``NEXUS_BACKCHANNEL_MODEL`` or
``--model PATH``; this worker never performs cache lookup, verification or download.
Startup emits ``{"ready":true}`` after model load or ``{"error":"model_failed",...}``. Requests
are JSON header lines ``{"samples":N,"bot_state":[8 float values]}`` followed by
N little-endian float32 mono samples at 16 kHz (1..960000). The decision reply is
``{"backchannel":p,"floor":p,"vad":p,"is_backchannel":bool,"is_floor":bool}``;
model state is retained between requests. Every request ends with exactly one
``{"done":true}`` line after its reply; reset returns its reset reply then the
terminator. ``{"reset":true}`` clears streaming state. Invalid headers/lengths and
truncated payloads receive ``bad_request``; inference errors receive ``model_failed``.
EOF exits; the parent-PID watchdog handles an abruptly killed Rust owner. HF is
offline.
"""
from __future__ import annotations
import argparse,json,os,sys
from pathlib import Path
import numpy as np
from ._runtime import offline_environment,parent_watchdog

CHUNK=640; THRESHOLD=.5
STATE_SHAPES={'audio_cache':(1,240),'stem_cache':(1,80,4),'block0_cache':(1,128,4),'block1_cache':(1,128,8),'block2_cache':(1,128,16),'block3_cache':(1,128,32),'gru_state':(2,1,192)}

def _session(path):
    if not path.is_file(): raise FileNotFoundError(f'verified model file missing: {path}')
    import onnxruntime as ort
    opts=ort.SessionOptions(); opts.execution_mode=ort.ExecutionMode.ORT_SEQUENTIAL; opts.inter_op_num_threads=1
    opts.graph_optimization_level=ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return ort.InferenceSession(str(path),sess_options=opts,providers=['CPUExecutionProvider'])
class Detector:
    def __init__(self,session): self.session=session; self.names=[o.name for o in session.get_outputs()]; self.reset()
    def reset(self):
        self.pending=np.zeros(0,np.float32); self.state={k:np.zeros(shape,np.float32) for k,shape in STATE_SHAPES.items()}; self.latest=None
    def feed(self,audio,row):
        b=np.concatenate((self.pending,audio)) if len(self.pending) else audio; off=0
        while len(b)-off>=CHUNK:
            chunk=b[off:off+CHUNK].reshape(1,CHUNK); off+=CHUNK
            state=np.stack([row,row]).reshape(1,2,8)
            outs=self.session.run(None,{'chunk':chunk,'bot_state':state,**self.state}); result=dict(zip(self.names,outs))
            intent=np.asarray(result['intent'],np.float32); vad=np.asarray(result['vad'],np.float32); probs=intent[0,-1]
            self.latest={'backchannel':float(probs[0]+probs[1]),'floor':float(probs[2]+probs[3]),'vad':float(vad[0,-1])}
            for name in STATE_SHAPES:
                if name+'_out' in result: self.state[name]=np.asarray(result[name+'_out'],np.float32)
        self.pending=np.array(b[off:],np.float32,copy=True); return self.latest

def _reply(out,obj): out.write(json.dumps(obj,separators=(',',':')).encode()+b'\n'); out.flush()
def _serve():
    p=argparse.ArgumentParser(); p.add_argument('--model',default=os.getenv('NEXUS_BACKCHANNEL_MODEL')); a=p.parse_args()
    offline_environment(); parent_watchdog(); out=sys.stdout.buffer; sys.stdout=sys.stderr
    try:
        if not a.model: raise FileNotFoundError('verified backchannel model path is required')
        model=Detector(_session(Path(a.model)))
    except BaseException as e: _reply(out,{'error':'model_failed','message':' '.join(str(e).split())[:300]}); return 1
    _reply(out,{'ready':True})
    for line in sys.stdin.buffer:
        try: req=json.loads(line)
        except (TypeError,ValueError): _reply(out,{'error':'bad_request','message':'invalid request header'}); _reply(out,{'done':True}); continue
        if not isinstance(req,dict): _reply(out,{'error':'bad_request','message':'invalid request header'}); _reply(out,{'done':True}); continue
        if req.get('reset') is True: model.reset(); _reply(out,{'reset':True}); _reply(out,{'done':True}); continue
        n=req.get('samples'); row=req.get('bot_state')
        if not isinstance(n,int) or isinstance(n,bool) or not 0<n<=960000 or not isinstance(row,list) or len(row)!=8:
            _reply(out,{'error':'bad_request','message':'invalid sample count or bot_state'}); _reply(out,{'done':True}); continue
        data=sys.stdin.buffer.read(n*4)
        if len(data)!=n*4: _reply(out,{'error':'bad_request','message':'truncated sample payload'}); _reply(out,{'done':True}); break
        try:
            decision=model.feed(np.frombuffer(data,dtype='<f4').astype(np.float32,copy=False),np.asarray(row,dtype=np.float32))
            if decision is None: _reply(out,{'backchannel':None,'floor':None,'vad':None,'is_backchannel':False,'is_floor':False})
            else:
                back,floor=decision['backchannel'],decision['floor']
                decision.update(is_backchannel=back>=THRESHOLD and back>floor,is_floor=floor>=THRESHOLD and floor>back)
                _reply(out,decision)
            _reply(out,{'done':True})
        except BaseException as e: _reply(out,{'error':'model_failed','message':' '.join(str(e).split())[:300]}); return 1
    return 0
if __name__=='__main__': raise SystemExit(_serve())
