"""Offline, model-only workers used by the Rust parent process.

The parent performs model lookup and integrity verification, then supplies verified
local model paths via command-line arguments or ``NEXUS_*_MODEL_DIR`` variables.
This package intentionally has no dependency on the legacy ``nexus`` package.
"""
