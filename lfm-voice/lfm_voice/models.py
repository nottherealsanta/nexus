"""Model, TTS and voice constants for the LFM voice server."""
TEXT_MODEL_ID = "LiquidAI/LFM3-1.7B-MLX-4bit"
PHONON_MODEL_ID = "hf://gradium/phonon-40m-en"
PHONON_REPO_ID = PHONON_MODEL_ID.removeprefix("hf://")
PHONON_QUANT = "q8"
PHONON_LANG = "en"
PHONON_VOICE_CATALOG_ID = "gradium/phonon-voices"
PHONON_VOICE_CATALOG_REVISION = "48cc4f312168a83651a71485b58640f09ad4bc36"
PHONON_VOICE_ID = "6MFfc37kq0sBjBjy"
PHONON_VOICE_NAME = "Sterling"
PHONON_VOICE_PATH = f"voices/{PHONON_VOICE_ID}.safetensors"
PHONON_MODEL_PATTERNS = [
    "config.json",
    "model.q8.gguf",
    "tokenizer*",
    "chat_template.jinja",
    "generation_config.json",
    "processor_config.json",
    "default-voice.safetensors",
    "README.md",
]
