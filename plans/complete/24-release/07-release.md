# 07 — Release 0.24.0

**After:** 06 (and the user's OK on the screenshots).

release-please: `release-please-config.json`, manifest `.release-please-manifest.json` (= 0.22.1), workflow
`.github/workflows/release.yml`. Last tag `v0.22.1`.

1. Push a commit to `main` with the footer `Release-As: 0.24.0`.
2. Merge the release PR release-please opens; check CHANGELOG's Unreleased notes moved under 0.24.0.
3. Check the GitHub release assets: `install.sh`, wheel, TUI binaries, `SHA256SUMS` (download and verify one sum).
4. Restart Core afterwards. No deploys (user: no homepage deploys for now).

Done when tag `v0.24.0` exists with all assets and the version shows in `nexus --version`.

**Status:** Done (2026-12-21). `Release-As` commit `304e1d99`; PR #115 merged as `5d9f4720` with the Unreleased
notes moved under 0.24.0 by hand (release-please left them under Unreleased), plus `/btw`, path-link and README
entries. The release includes the plan-25 inline-code path links (`3097be15`, `06109a0f`; user decision). Assets:
`install.sh`, wheel + sdist, TUI binaries (darwin arm64/x86_64, linux x86_64/aarch64), Rune darwin arm64/x86_64,
`nexus-web.tar.gz`, `SHA256SUMS`; `install.sh` and wheel sums verified. Two macOS-arm64 jobs were cancelled by
GitHub runner capacity and passed on `gh run rerun --failed`. `nexus --version` → 0.24.0; Core restarted.
Gate: Core red only on load-related flakes at full parallelism (green with `-n 4`); every other step green after
the nexus-tui rustfmt fix `d0704bc`. GitHub CI on main has been red for days (manager tests without the voice
extra, clock-dependent TUI schedule test); not addressed here.
