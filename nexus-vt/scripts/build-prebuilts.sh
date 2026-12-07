#!/usr/bin/env bash
# Produces the Nexus-built libghostty-vt static archives for the targets that
# have no official prebuilt (plans/66 step 4), and can publish them.
#
# Usage:
#   scripts/build-prebuilts.sh [--upload] [TARGET...]
#
# With no target arguments it builds:
#   wasm32-unknown-unknown
#   x86_64-unknown-linux-gnu
#   aarch64-unknown-linux-gnu
#
# Output (default `nexus-vt/dist/prebuilts`):
#   libghostty-vt-1.0.2-<target>.a
#   SHA256SUMS
#   RELEASE_NOTES.md
#
# `--upload` publishes them with `gh` to the prerelease
# `nexus-vt-prebuilt-1.0.2`, creating it if needed and replacing its assets.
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
tag="nexus-vt-prebuilt-$version"
cache="${GHOSTTY_VT_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/nexus/ghostty-vt}"
out="${OUT:-$root/dist/prebuilts}"
cargo="${CARGO:-cargo}"
upload=0
targets=()

for arg in "$@"; do
  case "$arg" in
    --upload) upload=1 ;;
    -*) printf 'unknown option: %s\n' "$arg" >&2; exit 2 ;;
    *) targets+=("$arg") ;;
  esac
done
if [[ ${#targets[@]} -eq 0 ]]; then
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

{
  printf 'Prebuilt static libghostty-vt archives for nexus-vt targets without an official prebuilt.\n\n'
  printf 'Built from libghostty-vt vt-%s with Zig 0.17 by `nexus-vt/scripts/build-prebuilts.sh`.\n\n' "$version"
  printf 'SHA-256:\n\n'
  while read -r sha name; do
    printf -- '- `%s`: `%s`\n' "$name" "$sha"
  done <"$out/SHA256SUMS"
} >"$out/RELEASE_NOTES.md"

printf '\narchives and checksums in %s:\n' "$out"
cat "$out/SHA256SUMS"

if [[ "$upload" -eq 1 ]]; then
  command -v gh >/dev/null 2>&1 || { printf 'gh is not on PATH\n' >&2; exit 1; }
  mapfile -t files < <(find "$out" -maxdepth 1 -type f \( -name '*.a' -o -name 'SHA256SUMS' \) | sort)
  if gh release view "$tag" >/dev/null 2>&1; then
    gh release upload "$tag" "${files[@]}" --clobber
  else
    gh release create "$tag" "${files[@]}" --prerelease \
      --title "nexus-vt prebuilts: libghostty-vt $version" \
      --notes-file "$out/RELEASE_NOTES.md"
  fi
  printf '\nrelease: %s\n' "$(gh release view "$tag" --json url --jq .url)"
fi
