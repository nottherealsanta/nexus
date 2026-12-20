# 07 — Release 0.24.0

**After:** 06 (and the user's OK on the screenshots).

release-please: `release-please-config.json`, manifest `.release-please-manifest.json` (= 0.22.1), workflow
`.github/workflows/release.yml`. Last tag `v0.22.1`.

1. Push a commit to `main` with the footer `Release-As: 0.24.0`.
2. Merge the release PR release-please opens; check CHANGELOG's Unreleased notes moved under 0.24.0.
3. Check the GitHub release assets: `install.sh`, wheel, TUI binaries, `SHA256SUMS` (download and verify one sum).
4. Restart Core afterwards. No deploys (user: no homepage deploys for now).

Done when tag `v0.24.0` exists with all assets and the version shows in `nexus --version`.
