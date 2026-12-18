"""End-of-turn candidate adapters for suite 17 evaluation (2026-12-18).

Pins the Hugging Face revisions and runs each candidate's published inference:
- Pikaia Smart Turn v3.2-Interview: same right-aligned 8 s Whisper features and ONNX
  interface as Smart Turn v3.2.
- OpenHRI Smart Turn Streaming: frozen v3.2 pooled encoder plus the tau-aware heads,
  using the release's numpy Whisper log-mel and offline one-window inference.
"""
from __future__ import annotations

import numpy as np
import onnxruntime as ort
from huggingface_hub import hf_hub_download

SAMPLE_RATE = 16000
WINDOW_SAMPLES = 8 * SAMPLE_RATE

PIKAIA_REPO = "pikaia-ai/smart-turn-v3.2-interview"
PIKAIA_REVISION = "3ae0f8039a3d619b8e00c456e2ab27ce435d3398"
PIKAIA_FILE = "smart-turn-v3.2-interview.onnx"
PIKAIA_LICENSE = "BSD-2-Clause"

OPENHRI_REPO = "OpenHRI/smart-turn-streaming"
OPENHRI_REVISION = "c2bffe455a2ab907de3f03ecb1d7ec2905c72442"
OPENHRI_ENCODER = "smart-turn-v3.2-encoder-pooled.onnx"
OPENHRI_HEADS = "eot-heads-v32.onnx"
OPENHRI_LICENSE = "BSD-2-Clause"

# Thresholds from the release's eot/pipecat_analyzer.py and rules/theta_tables.csv
# at the 0.2 / 0.5 / 1.2 s silence offsets.
OPENHRI_RULES = {
    "far5": (0.94, 0.94, 0.94),
    "far10": (0.92, 0.98, 0.86),
    "far15": (0.98, 0.88, 0.80),
}


def _session(path, threads=1):
    options = ort.SessionOptions()
    options.intra_op_num_threads = threads
    options.inter_op_num_threads = 1
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return ort.InferenceSession(path, sess_options=options, providers=["CPUExecutionProvider"])


def _whisper_logmel(x: np.ndarray) -> np.ndarray:
    """(80, 800) features as WhisperFeatureExtractor(chunk_length=8, do_normalize=True),
    matching OpenHRI's release/eval/ami_eval.py."""
    n_fft, hop, n_mels = 400, 160, 80
    if len(x) < WINDOW_SAMPLES:
        x = np.pad(x, (WINDOW_SAMPLES - len(x), 0))
    elif len(x) > WINDOW_SAMPLES:
        x = x[-WINDOW_SAMPLES:]
    x = np.asarray(x, dtype=np.float64)
    x = (x - x.mean()) / np.sqrt(x.var() + 1e-7)
    fft_freqs = np.linspace(0.0, SAMPLE_RATE / 2, n_fft // 2 + 1)

    def hz_to_mel(f):
        f = np.asarray(f, dtype=np.float64)
        out = 3.0 * f / 200.0
        hi = f >= 1000.0
        out[hi] = 15.0 + np.log(f[hi] / 1000.0) * (27.0 / np.log(6.4))
        return out

    def mel_to_hz(v):
        v = np.asarray(v, dtype=np.float64)
        out = 200.0 * v / 3.0
        hi = v >= 15.0
        out[hi] = 1000.0 * np.exp(np.log(6.4) / 27.0 * (v[hi] - 15.0))
        return out

    mel_pts = np.linspace(hz_to_mel([0.0])[0], hz_to_mel([SAMPLE_RATE / 2])[0], n_mels + 2)
    filter_freqs = mel_to_hz(mel_pts)
    diff = np.diff(filter_freqs)
    slopes = filter_freqs[None, :] - fft_freqs[:, None]
    fb = np.maximum(0.0, np.minimum(-slopes[:, :-2] / diff[None, :-1], slopes[:, 2:] / diff[None, 1:]))
    fb = (fb * (2.0 / (filter_freqs[2:n_mels + 2] - filter_freqs[:n_mels]))[None, :]).astype(np.float32)
    window = np.hanning(n_fft + 1)[:-1].astype(np.float32)
    pad = n_fft // 2
    xp = np.concatenate([x[1:pad + 1][::-1], x, x[-pad - 1:-1][::-1]])
    n_frames = 1 + (len(xp) - n_fft) // hop
    idx = np.arange(n_fft)[None, :] + hop * np.arange(n_frames)[:, None]
    frames = xp[idx] * window
    spec = np.abs(np.fft.rfft(frames, axis=1)) ** 2
    spec = spec[:-1] @ fb
    ls = np.log10(np.maximum(spec, 1e-10))
    ls = np.maximum(ls, ls.max() - 8.0)
    return ((ls + 4.0) / 4.0).T.astype(np.float32)


class PikaiaTurn:
    """Pikaia Smart Turn v3.2-Interview ONNX, drop-in for Smart Turn v3.2."""

    def __init__(self, threshold: float = 0.5):
        from transformers import WhisperFeatureExtractor

        self.threshold = float(threshold)
        path = hf_hub_download(
            PIKAIA_REPO, PIKAIA_FILE, revision=PIKAIA_REVISION, local_files_only=True
        )
        self.session = _session(path)
        self.features = WhisperFeatureExtractor(chunk_length=8)

    def classify(self, audio):
        audio = np.asarray(audio, dtype=np.float32)
        if not len(audio):
            return "invalid", 0.0
        if len(audio) > WINDOW_SAMPLES:
            audio = audio[-WINDOW_SAMPLES:]
        elif len(audio) < WINDOW_SAMPLES:
            audio = np.pad(audio, (WINDOW_SAMPLES - len(audio), 0), mode="constant", constant_values=0)
        inputs = self.features(
            audio,
            sampling_rate=SAMPLE_RATE,
            return_tensors="np",
            padding="max_length",
            max_length=WINDOW_SAMPLES,
            truncation=True,
            do_normalize=True,
        )
        features = inputs.input_features.squeeze(0).astype(np.float32)[None]
        probability = float(self.session.run(None, {"input_features": features})[0].reshape(-1)[0])
        label = "complete" if probability > self.threshold else "incomplete"
        return label, probability


class OpenHRIStreaming:
    """OpenHRI Smart Turn Streaming pooled encoder + tau-aware heads (offline one-window path)."""

    def __init__(self):
        encoder_path = hf_hub_download(
            OPENHRI_REPO, OPENHRI_ENCODER, revision=OPENHRI_REVISION, local_files_only=True
        )
        heads_path = hf_hub_download(
            OPENHRI_REPO, OPENHRI_HEADS, revision=OPENHRI_REVISION, local_files_only=True
        )
        self.encoder = _session(encoder_path, threads=1)
        self.heads = _session(heads_path, threads=1)

    def score(self, audio, tau: float) -> tuple[float, float]:
        feats = _whisper_logmel(np.asarray(audio, dtype=np.float32))
        mel20 = feats[:, -100:].reshape(80, 20, 5).mean(-1).T.astype(np.float32)[None]
        tau_feat = np.array([[tau / 2.5, np.log1p(tau), 0.0]], dtype=np.float32)
        _, pooled = self.encoder.run(
            None, {"input_features": feats[None].astype(np.float32)}
        )
        probs = self.heads.run(
            None,
            {
                "pooled": pooled.astype(np.float32),
                "mel20": mel20,
                "tau_feat": tau_feat,
            },
        )[0][0]
        return float(probs[0]), float(probs[1])

    def classify(self, audio, tau: float):
        p_end, _ = self.score(audio, tau)
        return "complete", p_end
