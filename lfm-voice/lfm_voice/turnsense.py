import numpy as np
import onnxruntime as ort
from huggingface_hub import hf_hub_download


SAMPLE_RATE = 16000
WINDOW_SAMPLES = 8 * SAMPLE_RATE


def cpu_session(path):
    options = ort.SessionOptions()
    options.intra_op_num_threads = 1
    options.inter_op_num_threads = 1
    return ort.InferenceSession(path, sess_options=options, providers=["CPUExecutionProvider"])


class TurnSense:
    """CPU implementation using the model's published Kaldi feature settings."""

    def __init__(self):
        import kaldi_native_fbank as kaldi

        def cached(filename):
            return hf_hub_download(
                "brgroup/TurnSense", f"TurnSense1.1/{filename}",
                revision="341dd68c9df87d74d35b9cee63a1dcf0fff24966", local_files_only=True,
            )

        self.session = cpu_session(cached("model_int8.onnx"))
        self.kaldi = kaldi
        self.options = kaldi.FbankOptions()
        frames = self.options.frame_opts
        frames.samp_freq = SAMPLE_RATE
        frames.dither = 0.0
        frames.window_type = "hamming"
        frames.frame_length_ms = 25
        frames.frame_shift_ms = 10
        frames.snip_edges = True
        self.options.mel_opts.num_bins = 80
        self.options.energy_floor = 0
        self.options.mel_opts.debug_mel = False

        # The checkpoint publishes Kaldi AddShift and Rescale normalization vectors.
        with open(cached("am.mvn"), encoding="utf-8") as stream:
            stats = iter(stream)
            vectors = {}
            for line in stats:
                fields = line.split()
                if fields and fields[0] in {"<AddShift>", "<Rescale>"}:
                    vectors[fields[0]] = np.asarray(next(stats).split()[3:-1], dtype=np.float32)
        self.shift = vectors["<AddShift>"]
        self.scale = vectors["<Rescale>"]

    def classify(self, audio):
        fbank = self.kaldi.OnlineFbank(self.options)
        fbank.accept_waveform(SAMPLE_RATE, (audio[-WINDOW_SAMPLES:] * 32768).tolist())
        frames = np.asarray([fbank.get_frame(i) for i in range(fbank.num_frames_ready)], dtype=np.float32)
        if not len(frames):
            return "invalid", 0.0
        # Stack seven frames, sampled every six, with edge replication.
        padded = np.pad(frames, ((3, 6), (0, 0)), mode="edge")
        indexes = np.arange(0, len(frames), 6)[:, None] + np.arange(7)
        feats = (padded[indexes].reshape(-1, 560) + self.shift) * self.scale
        (raw, *_) = self.session.run(None, {"feats": feats[None], "feat_lengths": np.array([len(feats)], dtype=np.int64)})
        probs = raw[0]
        if not (np.all((0 <= probs) & (probs <= 1)) and np.isclose(probs.sum(), 1)):
            probs = np.exp(probs - np.max(probs))
            probs /= probs.sum()
        return ("complete", "incomplete", "invalid")[int(probs.argmax())], float(probs[0])
