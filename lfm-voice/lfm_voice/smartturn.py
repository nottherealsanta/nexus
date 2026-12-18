import os

import numpy as np
import onnxruntime as ort
from huggingface_hub import hf_hub_download


SAMPLE_RATE = 16000
WINDOW_SAMPLES = 8 * SAMPLE_RATE
MODEL_REPO = "pipecat-ai/smart-turn-v3"
MODEL_REVISION = "f766f81d3cfdf7737ac64aad813d91bbfd56bf93"
MODEL_FILES = {
    "int8": "smart-turn-v3.2-cpu.onnx",
    "fp32": "smart-turn-v3.2-gpu.onnx",
}


def build_session(path):
    options = ort.SessionOptions()
    options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    options.inter_op_num_threads = 1
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return ort.InferenceSession(path, sess_options=options, providers=["CPUExecutionProvider"])


class SmartTurn:
    """pipecat-ai/smart-turn-v3 (v3.2) inference, following the reference predict_endpoint."""

    def __init__(self, variant=None):
        from transformers import WhisperFeatureExtractor

        self.variant = (variant or os.getenv("LFM_SMARTTURN_VARIANT", "int8")).lower()
        if self.variant not in MODEL_FILES:
            raise ValueError(f"unknown Smart Turn variant {self.variant!r}; expected int8 or fp32")
        self.threshold = float(os.getenv("LFM_SMARTTURN_THRESHOLD", "0.5"))
        path = hf_hub_download(
            MODEL_REPO, MODEL_FILES[self.variant],
            revision=MODEL_REVISION, local_files_only=True,
        )
        self.session = build_session(path)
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
        input_features = inputs.input_features.squeeze(0).astype(np.float32)
        input_features = np.expand_dims(input_features, axis=0)
        outputs = self.session.run(None, {"input_features": input_features})
        probability = float(outputs[0][0].item())
        label = "complete" if probability > self.threshold else "incomplete"
        return label, probability
