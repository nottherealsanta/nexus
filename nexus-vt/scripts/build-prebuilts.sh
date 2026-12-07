#!/usr/bin/env bash
# Produces the Nexus-built libghostty-vt static archives for the targets that
# have no official prebuilt (plans/66 step 4). It does not upload anything.
#
# Usage:
#   scripts/build-prebuilts.sh [TARGET...]
#
# With no target arguments it builds:
#   wasm32-unknown-unknown
#   x86_64-unknown-linux-gnu
#   aarch64-unknown-linux-gnu
#
# Output (default `nexus-vt/dist/prebuilts`):
#   libghostty-vt-1.0.2-<target>.a
#   SHA256SUMS
#
# Set OUT to choose the output directory. Set CARGO to use a specific cargo,
# and install the Rust standard library for every cross target first:
#   rustup target add wasm32-unknown-unknown \
#     x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
#
# The first run downloads Zig 0.17 into the Nexus cache and builds
# libghostty-vt from the pinned source tarball. Nothing is installed globally.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
version="1.0.2"
cache="${GHOSTTY_VT_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/nexus/ghostty-vt}"
out="${OUT:-$root/dist/prebuilts}"
cargo="${CARGO:-cargo}"

if [[ $# -gt 0 ]]; then
  targets=("$@")
else
  targets=(wasm32-unknown-unknown x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu)
fi

mkdir -p "$out"
: >"$out/SHA256SUMS"

for target in "${targets[@]}"; do
  printf 'building nexus-vt for %s\n' "$target" >&2
  "$cargo" build --manifest-path "$root/Cargo.toml" --target "$target"
  src="$cache/vt-$version-$target/libghostty-vt.a"
  if [[ ! -f "$src" ]]; then
    printf 'missing %s after the build\n' "$src" >&2
    exit 1
  fi
  dest="$out/libghostty-vt-$version-$target.a"
  cp "$src" "$dest"
  printf '  %s (%s bytes)\n' "$dest" "$(wc -c <"$dest" | tr -d ' ')" >&2
  (cd "$out" && shasum -a 256 "$(basename "$dest")") >>"$out/SHA256SUMS"
done

printf '\narchives and checksums in %s:\n' "$out"
cat "$out/SHA256SUMS"
