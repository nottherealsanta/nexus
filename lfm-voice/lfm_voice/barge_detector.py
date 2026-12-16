"""Trelis's barge detector with optional voice isolation. Apache-2.0; see LICENSE.

One instance per microphone stream. Calls are synchronous and must be serialized.
"""
from dataclasses import dataclass
from hashlib import sha256
from importlib.util import find_spec
from pathlib import Path

import numpy as np

SAMPLE_RATE = 16000
FRAME_SAMPLES = 512
FRAME_MS = 32
BASE_MODEL = "UsefulSensors/moonshine-tiny"
BASE_REVISION = "390624ed33d594443aa4aa221f5b9f283b545b5a"
CHECKPOINT_SHA256 = "8047fd4a614f0e2c25ba6e3a169daf584f5ae4f5fdb9d1314302a71a923a3546"


def load_score_fn(checkpoint_path=None, *, token=None):
    """Load the published head/adapters and automatically fetch the pinned base."""
    import torch
    from huggingface_hub import hf_hub_download
    from torch import nn
    from transformers import MoonshineModel

    path = Path(checkpoint_path) if checkpoint_path else Path(__file__).with_name("barge-in-detector.pt")
    if checkpoint_path is None and not path.is_file():
        path = Path(hf_hub_download("Trelis/barge-in-detector", "barge-in-detector.pt", token=token))
    if sha256(path.read_bytes()).hexdigest() != CHECKPOINT_SHA256:
        raise ValueError("Checkpoint does not match the released Trelis model")
    ck = torch.load(path, map_location="cpu", weights_only=True)
    state = ck["state"]

    class Head(nn.Module):
        def __init__(self):
            super().__init__()
            self.lw = nn.Parameter(torch.zeros(state["lw"].shape[0]))
            hidden, dim = state["net.0.weight"].shape
            self.net = nn.Sequential(nn.Linear(dim, hidden), nn.GELU(),
                                     nn.Dropout(0.0), nn.Linear(hidden, 1))

        def forward(self, hs):
            return self.net((torch.softmax(self.lw, 0)[:, None, None] * hs).sum(0)).squeeze(-1)

    class LoRALinear(nn.Module):
        def __init__(self, base, rank, alpha):
            super().__init__()
            self.base = base
            self.a = nn.Linear(base.in_features, rank, bias=False)
            self.b = nn.Linear(rank, base.out_features, bias=False)
            self.s = alpha / rank

        def forward(self, x):
            return self.base(x) + self.b(self.a(x)) * self.s

    head = Head().eval()
    head.load_state_dict(state)
    model = MoonshineModel.from_pretrained(BASE_MODEL, revision=BASE_REVISION, token=token).eval()
    for module, rank in [(model.encoder, ck["lora"]["enc"]), (model.decoder, ck["lora"]["dec"])]:
        if not rank:
            continue
        for _, sub in list(module.named_modules()):
            for attr in ("q_proj", "k_proj", "v_proj", "out_proj"):
                linear = getattr(sub, attr, None)
                if isinstance(linear, nn.Linear):
                    setattr(sub, attr, LoRALinear(linear, rank, ck["lora"]["alpha"]))
        result = module.load_state_dict(ck["lora_state"], strict=False)
        if result.unexpected_keys or any(".a." in key or ".b." in key for key in result.missing_keys):
            raise ValueError("Adapter keys do not match the Moonshine base")
    start_id = int(model.config.decoder_start_token_id or 1)

    @torch.inference_mode()
    def score(window):
        audio = torch.as_tensor(np.asarray(window, dtype=np.float32))[None, :]
        encoded = model.encoder(audio).last_hidden_state
        decoded = model.decoder(input_ids=torch.full((1, 1), start_id, dtype=torch.long),
                                encoder_hidden_states=encoded, output_hidden_states=True)
        hs = torch.stack([h[:, 0, :] for h in decoded.hidden_states], 0).float()
        return float(torch.sigmoid(head(hs))[0])

    return score


def load_vad_fn():
    """Silero ONNX with independent recurrent state for this stream."""
    import onnxruntime as ort

    spec = find_spec("silero_vad")
    path = Path(spec.origin).parent / "data" / "silero_vad.onnx"
    options = ort.SessionOptions()
    options.inter_op_num_threads = options.intra_op_num_threads = 1
    session = ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])
    state = np.zeros((2, 1, 128), np.float32)
    context = np.zeros((1, 64), np.float32)

    def prob(frame):
        nonlocal state, context
        x = np.concatenate([context, frame.reshape(1, -1)], axis=1)
        out, state = session.run(None, {"input": x, "state": state, "sr": np.array(SAMPLE_RATE, np.int64)})
        context = x[:, -64:]
        return float(out[0][0])

    def reset():
        nonlocal state, context
        state = np.zeros((2, 1, 128), np.float32)
        context = np.zeros((1, 64), np.float32)

    prob.reset = reset
    return prob


@dataclass(frozen=True)
class BargeEvent:
    kind: str
    at_ms: float
    speech_ms: float
    score: float = 0.0
    reason: str = ""


class BargeDetector:
    """VAD, classifier and explicit playback arming for 16 kHz mono PCM16 LE.

    Event times are relative to playback_started(). Feed only audio captured after
    the matching playback transition. A barge event asks the application to stop
    playback; it does not stop audio hardware or disarm the detector itself.
    """

    def __init__(self, *, score_fn=None, prob_fn=None, threshold=0.5,
                 reflex_window_ms=1000.0, checkpoint_path=None, token=None, enhancer=None):
        if not 0 <= threshold <= 1 or reflex_window_ms < 0:
            raise ValueError("threshold must be in [0, 1]; reflex_window_ms must be nonnegative")
        self.score_fn = score_fn if score_fn is not None else load_score_fn(checkpoint_path, token=token)
        self.prob_fn = prob_fn if prob_fn is not None else load_vad_fn()
        self.threshold = threshold
        self.reflex_window_ms = reflex_window_ms
        self.enhancer = enhancer
        self.playing = False
        self._reset()

    def _reset(self):
        if self.enhancer is not None:
            self.enhancer.reset()
        self._buffer = np.zeros(0, np.float32)
        self._context = np.zeros(0, np.float32)
        self._elapsed = self._guard = self._quiet = self._speech = self._smooth = 0.0
        self._speaking = self._fired = False
        reset = getattr(self.prob_fn, "reset", None)
        if reset is not None:
            reset()

    def playback_started(self, *, new_reply=True):
        """Arm at the first audible sample, never when TTS generation merely begins.

        new_reply=False arms an already-started reply without reopening its reflex.
        Calling this again starts a fresh audio context, even if already armed.
        """
        self._reset()
        self.playing = True
        self._reflex = self.reflex_window_ms if new_reply else 0.0

    def playback_stopped(self):
        """Disarm when playback ends/is discarded; drop partial frames and VAD state."""
        self.playing = False
        self._reset()

    def feed(self, pcm16: bytes) -> list[BargeEvent]:
        """Feed arbitrary whole-sample chunks; unarmed audio cannot trigger events."""
        if len(pcm16) % 2:
            raise ValueError("PCM16 must contain an even number of bytes")
        if not self.playing:
            return []
        samples = np.frombuffer(pcm16, dtype="<i2").astype(np.float32) / 32768.0
        if self.enhancer is not None:
            samples = np.asarray(self.enhancer.process(samples), dtype=np.float32)
            if samples.ndim != 1 or not np.isfinite(samples).all():
                raise ValueError("Enhancer must return finite mono samples")
        self._buffer = np.concatenate([self._buffer, samples])
        events = []
        while len(self._buffer) >= FRAME_SAMPLES:
            frame, self._buffer = self._buffer[:FRAME_SAMPLES], self._buffer[FRAME_SAMPLES:]
            events.extend(self._step(frame))
        return events

    def _step(self, frame):
        self._elapsed += FRAME_MS
        self._context = np.concatenate([self._context, frame])[-2 * SAMPLE_RATE:]
        raw = float(self.prob_fn(frame))
        self._smooth = 0.35 * self._smooth + 0.65 * raw
        self._guard = self._guard + FRAME_MS if raw >= 0.8 else 0.0
        confirmed = self._guard >= 160.0
        confirmed_ms = self._guard if confirmed else 0.0
        if confirmed:
            self._guard = 0.0
        events = []
        if not self._speaking:
            if not confirmed:
                return events
            self._speaking = True
            self._speech = confirmed_ms
            self._quiet = 0.0
            self._fired = False
            events.append(BargeEvent("speech_onset", self._elapsed, self._speech))
        else:
            self._speech += FRAME_MS
            self._quiet = self._quiet + FRAME_MS if self._smooth < 0.35 else 0.0
        if confirmed and not self._fired:
            reflex = self._elapsed <= self._reflex
            score = 0.0 if reflex else float(self.score_fn(self._context.copy()))
            if reflex or score >= self.threshold:
                self._fired = True
                events.append(BargeEvent("barge", self._elapsed, self._speech, score,
                                         "early_vad" if reflex else "classifier"))
        if self._quiet >= 550.0:
            events.append(BargeEvent("speech_over", self._elapsed, self._speech))
            self._speaking = self._fired = False
            self._speech = self._quiet = 0.0
        return events
