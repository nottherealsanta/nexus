"""The assistant's voice: the English voices of the Phonon catalogue and the sentences used to preview one.

Names match `ptts.catalog_voices()` (the voice files come from the gradium/phonon-voices Hugging Face repo and
are fetched on first use). `default` is the model's own built-in voice. Keep the list in step with `options` of
`dictation.tts_voice` in interface/manifest.toml.
"""

from __future__ import annotations

import random

DEFAULT_VOICE = "default"

VOICES = (
    DEFAULT_VOICE,
    "Zoey", "Juniper", "Everly", "Harper", "Hadley", "Delia",
    "Easton", "Micah", "Trevor", "Russell", "Preston", "Miles",
    "Maeve", "Freya", "Pippa", "Elodie-Rose", "Imogen", "Lottie", "Bryony",
    "Alfie", "Hugh", "Edwin", "Spencer", "Toby", "Teddy",
)

PREVIEW_SENTENCES = (
    "Good morning. Your tests passed, and the branch is ready to merge whenever you are.",
    "I found three places that call that function, and only one of them needs to change.",
    "The build finished in forty seconds. Nothing is on fire, which is always a pleasant surprise.",
    "Quick update: the refactor is done, the docs are current, and I left the messy parts alone.",
    "If you could hear a pin drop in this codebase, it would be a very well named pin.",
)


def valid(name: object) -> bool:
    return isinstance(name, str) and name in VOICES


def preview_sentence() -> str:
    return random.choice(PREVIEW_SENTENCES)
