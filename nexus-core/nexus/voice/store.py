"""Pinned STT snapshot manifests and integrity checks.

Model bytes live only in the standard Hugging Face hub cache. This module has
no downloader and never consults Nexus state directories.

Two STT engines are pinned: Cohere Transcribe 2 Nano (MLX 8-bit, the default on
Apple silicon) and Moondream's packed ternary Parakeet Redux (Photon, the
fallback and Linux default). Photon reads the base-3 packed weights directly;
Nexus never expands them into an f32 Transformers model.
"""

from __future__ import annotations

import hashlib
import platform
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path, PurePosixPath

from . import hf_cache

MODEL_ID = "moondream/parakeet-redux"
REVISION = "2bf128600aac4b16946f7ed8372e56117fe5e23b"
COHERE_MODEL_ID = "mlx-community/cohere-transcribe-2.0-nano-8bit"
COHERE_REVISION = "a672c2ff33b580749bd81473b4526a1a0b021e9f"
MLX_AUDIO_COMMIT = "1e3eb780dc1f35913170c174988257a244d13246"
BARK_MODEL_ID = "ConwayResearch/Underdog-Bark-3.0-Clean"
PHOTON_VERSION = "2.6.1"
KESTREL_VERSION = "0.9.1"
MLX_AUDIO_VERSION = "0.6.12"
MLX_VERSION = "0.32.5"
REVIEWED_RUNTIME = {"moondream": PHOTON_VERSION, "kestrel": KESTREL_VERSION}

# One HF snapshot is the whole runtime input. Photon loads the packed ternary
# encoder from model.safetensors and reads ternary.json for the packing layout.
MANIFEST: dict[str, tuple[int, str]] = {
    "model.safetensors": (
        177_774_490,
        "78ec25733ee0d0c1586d1346fc86db9d0c2e436e3a8ab1d32a82d1bb8f848d21",
    ),
    "config.json": (
        12_988,
        "503c653b2e3bb788adbcb04f5abdee532d958686564081baeed133ff10143f6e",
    ),
    "ternary.json": (
        57_970,
        "1221c6d3ce901ffe09c089da758a8db8b76189f80cff41c5afc244fc61e2051d",
    ),
    "tokenizer.json": (
        1_159_960,
        "bd321b096832a3f270bd3b2a88823957920f1a5c5ada71114a26ea729d0cbe91",
    ),
}

# mlx-audio loads the whole verified snapshot; every tree file except README.md
# and .gitattributes is part of the runtime input.
COHERE_MANIFEST: dict[str, tuple[int, str]] = {
    "config.json": (2_422, "1d19bb6e8606415cc7471971fc8dd9fb06793167c2205a926584f1e98a73bc59"),
    "generation_config.json": (250, "66f1c7bee7c16a0ec29b660a9c178693aa3aebc527b5b49491eae5485f947bf4"),
    "model.safetensors": (564_756_357, "f2f6c7d47702ff49b4b17d94f1876d92e136d6abfd74cc2364ddf0769764790f"),
    "model.safetensors.index.json": (121_012, "dec1badb7abe7cf7402daba85a426daafcfda7ca8c437b697013c9235f35dc74"),
    "processor_config.json": (1_187, "c6b8badb39b4621af0348edf9c2fca088ff178d8b6e664933c5023ced493b773"),
    "special_tokens_map.json": (4_086, "d385b32b139031cd70ae6d5010b6ad47803e4e5e672418a8e2a10353eddb09bf"),
    "tokenizer.json": (1_816_684, "e1d0e811976d86979b8d4320d26b52c626b45588b1d9bb39846613bdb054fee5"),
    "tokenizer_config.json": (4_238, "9acb489676f6933e83f121cb0974d1f055b283dca5b7bf7c99cc647c7942abc3"),
    "chat_template.jinja": (1_921, "54a355aeca36937a3152140f93316847497717c68bdcbd534ec0db154812746c"),
    "alignment_tokenizer/tokenizer.json": (1_639_617, "f8cc0473d6eddf38289a2084c3a12bbf211911ff95819fe5f3ee43c113bb1587"),
    "alignment_tokenizer/tokenizer_config.json": (269, "0c661b8af99274bf302673793b8e85ae90050d330a8be42cf121f61c64c75f68"),
}


@dataclass(frozen=True)
class RepoSnapshot:
    repo: str
    revision: str
    files: tuple[str, ...]


REPOS = (
    RepoSnapshot(MODEL_ID, REVISION, tuple(MANIFEST)),
    RepoSnapshot(COHERE_MODEL_ID, COHERE_REVISION, tuple(COHERE_MANIFEST)),
)
EXPECTED_SIZES = {
    MODEL_ID: sum(size for size, _ in MANIFEST.values()),
    COHERE_MODEL_ID: sum(size for size, _ in COHERE_MANIFEST.values()),
}
EXPECTED_SIZE = EXPECTED_SIZES[MODEL_ID]


def default_stt_model(system: str | None = None, machine: str | None = None) -> str:
    """The effective default STT model: Cohere on Apple silicon, Parakeet elsewhere."""
    system = platform.system() if system is None else system
    machine = (platform.machine() if machine is None else machine).lower()
    return COHERE_MODEL_ID if system == "Darwin" and machine == "arm64" else MODEL_ID


@dataclass(frozen=True)
class ModelPaths:
    """The verified HF snapshot Photon loads."""

    model_dir: Path


class ModelVerificationError(ValueError):
    """A pinned snapshot is present but does not match the manifest."""


def manifest_for(repo: str) -> dict[str, tuple[int, str]]:
    spec = next((item for item in REPOS if item.repo == repo), None)
    if spec is None:
        raise ValueError(f"no pinned voice manifest for {repo}")
    manifest = COHERE_MANIFEST if repo == COHERE_MODEL_ID else MANIFEST
    return {name: manifest[name] for name in spec.files}


def unsupported_reason(repo: str, *, system: str | None = None, machine: str | None = None) -> str | None:
    """Why an STT repo cannot run here, with an explicit migration path for Bark users."""
    if repo == MODEL_ID:
        return None
    if repo == COHERE_MODEL_ID:
        system = platform.system() if system is None else system
        machine = (platform.machine() if machine is None else machine).lower()
        if system == "Darwin" and machine == "arm64":
            return None
        return (
            f"{COHERE_MODEL_ID} needs macOS on Apple silicon; "
            f'use [voice] stt_model = "{MODEL_ID}" on this platform'
        )
    if repo == BARK_MODEL_ID:
        return (
            "Underdog Bark is no longer supported. Set [voice] stt_model = "
            f'"{COHERE_MODEL_ID}" on Apple silicon or "{MODEL_ID}" elsewhere in config.toml '
            "and download the new model. Cached Bark files are left in place."
        )
    return f"Only the pinned {COHERE_MODEL_ID} and {MODEL_ID} STT models are supported"


def verify_snapshot(
    repo: str,
    directory: Path,
    manifest: Mapping[str, tuple[int, str]] | None = None,
) -> Path:
    """Check every expected file's exact size and SHA-256, then return the snapshot."""
    expected = dict(manifest if manifest is not None else manifest_for(repo))
    directory = Path(directory)
    if not directory.is_dir():
        raise FileNotFoundError("voice snapshot is missing")
    for name, (size, digest) in expected.items():
        pure = PurePosixPath(name)
        if not pure.parts or pure.is_absolute() or ".." in pure.parts or name in {".", ".."}:
            raise ModelVerificationError("invalid voice manifest path")
        path = directory / name
        try:
            stat = path.stat()
        except OSError as exc:
            raise ModelVerificationError(f"voice snapshot is missing {name}") from exc
        if not path.is_file() or stat.st_size != size:
            raise ModelVerificationError(f"voice snapshot size mismatch for {name}")
        try:
            with path.open("rb") as stream:
                actual = hashlib.file_digest(stream, "sha256").hexdigest()
        except OSError as exc:
            raise ModelVerificationError(f"cannot read voice snapshot file {name}") from exc
        if actual != digest:
            raise ModelVerificationError(f"voice snapshot hash mismatch for {name}")
    return directory


class ModelStore:
    """Read and verify the pinned snapshot in the standard HF cache."""

    def __init__(self, repo: str | None = None) -> None:
        self.repo = repo
        self._verified: dict[Path, tuple[tuple[int, int, int, int], ...]] = {}

    def cache_sizes(self) -> dict[str, int]:
        """Current blob bytes for the pinned repositories, including partial blobs."""
        return {repo.repo: hf_cache.size(repo.repo) for repo in REPOS}

    def verified_paths(self, repo: str | None = None) -> ModelPaths:
        selected = repo or self.repo or MODEL_ID
        spec = next((item for item in REPOS if item.repo == selected), None)
        if spec is None:
            raise ValueError(f"no pinned voice manifest for {selected}")
        directory = hf_cache.find(spec.repo, spec.revision, list(spec.files))
        if directory is None:
            raise FileNotFoundError("voice model is not fully cached")
        signatures = []
        for name in spec.files:
            path = directory / name
            stat = path.stat()
            signatures.append((stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns, getattr(stat, "st_ino", 0)))
        marker = tuple(signatures)
        if self._verified.get(directory) != marker:
            verify_snapshot(spec.repo, directory, manifest_for(spec.repo))
            self._verified[directory] = marker
        return ModelPaths(directory)


__all__ = [
    "BARK_MODEL_ID",
    "COHERE_MANIFEST",
    "COHERE_MODEL_ID",
    "COHERE_REVISION",
    "EXPECTED_SIZE",
    "EXPECTED_SIZES",
    "KESTREL_VERSION",
    "MANIFEST",
    "MLX_AUDIO_COMMIT",
    "MLX_AUDIO_VERSION",
    "MLX_VERSION",
    "MODEL_ID",
    "PHOTON_VERSION",
    "REPOS",
    "REVIEWED_RUNTIME",
    "REVISION",
    "ModelPaths",
    "ModelStore",
    "ModelVerificationError",
    "default_stt_model",
    "manifest_for",
    "unsupported_reason",
    "verify_snapshot",
]
