import argparse
import os


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="command", required=True)
    serve = sub.add_parser("serve")
    serve.add_argument("--port", type=int, default=int(os.getenv("LFM_PORT", "7861")))
    serve.add_argument("--tools", choices=("demo", "manager"), default="demo")
    serve.add_argument("--barge", choices=("trelis", "bcdet", "off"), default=os.getenv("LFM_BARGE", "trelis"))
    serve.add_argument("--barge-gate", choices=("on", "off"), default=os.getenv("LFM_BARGE_GATE", "on"))
    serve.add_argument("--turn", choices=("turnsense", "smartturn", "combo"), default=os.getenv("LFM_TURN", "combo"))
    sub.add_parser("download")
    args = parser.parse_args()
    if args.command == "download":
        os.environ["HF_HUB_OFFLINE"] = "0"
        from huggingface_hub import hf_hub_download, snapshot_download
        from .models import (
            PHONON_MODEL_PATTERNS,
            PHONON_REPO_ID,
            PHONON_VOICE_CATALOG_ID,
            PHONON_VOICE_CATALOG_REVISION,
            PHONON_VOICE_PATH,
            TEXT_MODEL_ID,
        )
        snapshot_download(TEXT_MODEL_ID)
        snapshot_download(PHONON_REPO_ID, allow_patterns=PHONON_MODEL_PATTERNS)
        hf_hub_download(PHONON_VOICE_CATALOG_ID, PHONON_VOICE_PATH, revision=PHONON_VOICE_CATALOG_REVISION)
        snapshot_download("LiquidAI/LFM3-Audio-2B-MLX-4bit")
        snapshot_download("mlx-community/cohere-transcribe-2.0-nano-8bit", revision="a672c2ff33b580749bd81473b4526a1a0b021e9f")
        snapshot_download("brgroup/TurnSense", revision="341dd68c9df87d74d35b9cee63a1dcf0fff24966", allow_patterns="TurnSense1.1/*")
        snapshot_download(
            "pipecat-ai/smart-turn-v3",
            revision="f766f81d3cfdf7737ac64aad813d91bbfd56bf93",
            allow_patterns=("smart-turn-v3.2-cpu.onnx", "smart-turn-v3.2-gpu.onnx"),
        )
        snapshot_download("Trelis/barge-in-detector")
        from .bcdet import MODEL_ID as BCDET_ID, MODEL_REVISION as BCDET_REVISION, ONNX_FILE
        hf_hub_download(BCDET_ID, ONNX_FILE, revision=BCDET_REVISION)
        hf_hub_download(BCDET_ID, "model.json", revision=BCDET_REVISION)
        snapshot_download("UsefulSensors/moonshine-tiny", revision="390624ed33d594443aa4aa221f5b9f283b545b5a")
        return
    os.environ["LFM_PORT"] = str(args.port)
    os.environ["LFM_TOOLS"] = args.tools
    os.environ["LFM_BARGE"] = args.barge
    os.environ["LFM_BARGE_GATE"] = args.barge_gate
    os.environ["LFM_TURN"] = args.turn
    from .server import app, MAX_BYTES
    import uvicorn
    uvicorn.run(app, host="127.0.0.1", port=args.port, ws_max_size=MAX_BYTES, access_log=False)


if __name__ == "__main__":
    main()
