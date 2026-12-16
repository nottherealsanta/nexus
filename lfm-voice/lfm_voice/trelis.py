import os
from pathlib import Path

from huggingface_hub import hf_hub_download

from . import barge_detector


def load_trelis():
    local = os.getenv("LFM_TRELIS_DIR")
    checkpoint = (Path(local) / "barge-in-detector.pt" if local else
                  Path(hf_hub_download("Trelis/barge-in-detector", "barge-in-detector.pt")))
    import torch

    torch.set_num_threads(2)
    score = barge_detector.load_score_fn(checkpoint)
    return lambda: barge_detector.BargeDetector(score_fn=score)
