#!/bin/sh
# Exercises install.sh's release path with no network: a file:// mirror, a stub uv, and a stub curl
# that answers 504 twice for the TUI (GitHub's asset edge does this) and then works. Also checks that
# a download that never succeeds installs nothing, that firecrawl-local comes from its own checksum-verified
# release (a legacy Nexus asset is ignored), that a bad firecrawl-local checksum stops the install, that a
# missing firecrawl-local release only warns, and that --uninstall still removes old binaries.
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT INT TERM

VERSION=v9.9.9
CORE="nexus-core-$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)"
TUI="nexus-tui-$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)"
RUNE="nexus-rune-$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)"
REL="$TMP/releases/download/$VERSION"
mkdir -p "$REL" "$TMP/bin"

fail() { printf 'install test: %s\n' "$*" >&2; exit 1; }

sums() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

# The installed command stands in for the daemon too: it logs what the installer asks of it.
cat > "$REL/$CORE" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >> "$NEXUS_TEST_DAEMON_LOG"
case "$*" in
  'daemon status') printf '%s\n' "$NEXUS_TEST_DAEMON_STATE" ;;
  'daemon stop'|'daemon start') exit 0 ;;
  *) exit 1 ;;
esac
EOF
mkdir -p "$TMP/sidecar/nexus_sidecar"
printf 'kernel host\n' > "$TMP/sidecar/nexus_sidecar/host.py"
for file in pyproject.toml uv.lock README.md; do printf '%s\n' "$file" > "$TMP/sidecar/$file"; done
tar -C "$TMP/sidecar" -czf "$REL/nexus-sidecar.tar.gz" nexus_sidecar pyproject.toml uv.lock README.md
printf 'binary\n' > "$REL/$TUI"
printf 'rune binary\n' > "$REL/$RUNE"
# Older Nexus releases shipped this; the installer must prefer the firecrawl-local-builds release.
LEGACY_FC="firecrawl-local-$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)"
printf 'legacy scraper\n' > "$REL/$LEGACY_FC"
mkdir -p "$TMP/web/Nexus"
printf 'nsh web\n' > "$TMP/web/Nexus/index.html"
printf 'nsh host\n' > "$TMP/web/serve.mjs"
tar -C "$TMP/web" -czf "$REL/nexus-web.tar.gz" Nexus serve.mjs
(cd "$REL" && sums "$CORE" nexus-sidecar.tar.gz "$TUI" "$RUNE" "$LEGACY_FC" nexus-web.tar.gz > SHA256SUMS)

# The external contract: firecrawl-local-{darwin|linux}-{arm64|amd64} and SHA256SUMS under v0.1.1.
FC_ARCH="$(uname -m)"
case "$FC_ARCH" in arm64|aarch64) FC_ARCH=arm64 ;; x86_64|amd64) FC_ARCH=amd64 ;; esac
FC="firecrawl-local-$(uname -s | tr '[:upper:]' '[:lower:]')-$FC_ARCH"
FCREL="$TMP/firecrawl/releases/download/v0.1.1"
mkdir -p "$FCREL"
printf 'external scraper\n' > "$FCREL/$FC"
(cd "$FCREL" && sums "$FC" > SHA256SUMS)

# The external contract: nexus-browser-engine-0.1.3-{darwin|linux}-{arm64|amd64}.tar.gz and SHA256SUMS under v0.1.3.
ENG="nexus-browser-engine-0.1.3-$(uname -s | tr '[:upper:]' '[:lower:]')-$FC_ARCH.tar.gz"
ENGREL="$TMP/engine/releases/download/v0.1.3"
mkdir -p "$ENGREL" "$TMP/eng-src/Nexus Browser Engine.app/Contents/MacOS"
printf '#!/bin/sh\necho engine\n' > "$TMP/eng-src/Nexus Browser Engine.app/Contents/MacOS/nexus-browser-engine"
chmod +x "$TMP/eng-src/Nexus Browser Engine.app/Contents/MacOS/nexus-browser-engine"
ln -s "nexus-browser-engine" "$TMP/eng-src/Nexus Browser Engine.app/Contents/MacOS/nexus-browser-engine-link"
tar -C "$TMP/eng-src" -czf "$ENGREL/$ENG" "Nexus Browser Engine.app"
(cd "$ENGREL" && sums "$ENG" > SHA256SUMS)

cat > "$TMP/bin/uv" <<'EOF'
#!/bin/sh
printf 'uv %s\n' "$*" >> "$UV_LOG"
case "$*" in
  'sync '*) if [ "${UV_FAIL:-0}" = 1 ]; then echo 'uv: simulated error' >&2; exit 1; fi ;;
  'tool list') if [ "${OLD_TOOL:-0}" = 1 ]; then echo 'nexus10 v0.25.0'; fi ;;
esac
EOF
chmod +x "$TMP/bin/uv"

curl_stub() { # fail the TUI download the first $1 times; 0 means always
  real="$(command -v curl)"
  cat > "$TMP/bin/curl" <<EOF
#!/bin/sh
case "\$*" in
  *$TUI*)
    n=\$(cat "$TMP/attempts" 2>/dev/null || echo 0); n=\$((n + 1)); echo "\$n" > "$TMP/attempts"
    if [ "$1" -eq 0 ] || [ "\$n" -le "$1" ]; then
      echo 'curl: (22) The requested URL returned error: 504' >&2
      exit 22
    fi ;;
esac
exec "$real" "\$@"
EOF
  chmod +x "$TMP/bin/curl"
}

run() { # prefix
  rm -f "$TMP/attempts"
  NEXUS10_HOME="${TEST_HOME:-$TMP/no-home}" NEXUS_TEST_DAEMON_STATE="${NEXUS_TEST_DAEMON_STATE:-stopped}" \
    NEXUS_TEST_DAEMON_LOG="$TMP/daemon.log" UV_LOG="$TMP/uv.log" PATH="$TMP/bin:$PATH" PREFIX="$1" \
    NEXUS_RELEASE_BASE="file://$TMP/releases" \
    NEXUS_FIRECRAWL_BASE="${NEXUS_FIRECRAWL_BASE:-file://$TMP/firecrawl/releases/download}" \
    NEXUS_BROWSER_ENGINE_BASE="${NEXUS_BROWSER_ENGINE_BASE:-file://$TMP/engine/releases/download}" \
    sh "$ROOT/install.sh" --release "$VERSION"
}


# A flaky edge: two 504s, then the real bytes.
curl_stub 2
: > "$TMP/uv.log"
run "$TMP/one" > "$TMP/out" 2> "$TMP/err" || { cat "$TMP/err"; fail "a transient 504 sank the install"; }
[ "$(cat "$TMP/one/bin/nexus-tui")" = binary ] || fail "the TUI was not installed"
[ "$(cat "$TMP/one/bin/nexus-rune")" = 'rune binary' ] || fail "nexus-rune was not installed"
[ -x "$TMP/one/bin/nexus-rune" ] || fail "nexus-rune is not executable"
[ "$(cat "$TMP/one/bin/firecrawl-local")" = 'external scraper' ] || fail "firecrawl-local was not installed from its own release"
[ -x "$TMP/one/bin/firecrawl-local" ] || fail "firecrawl-local is not executable"
ENG_BIN="$TMP/one/lib/nexus/browser-engine/0.1.3/Nexus Browser Engine.app/Contents/MacOS/nexus-browser-engine"
[ -x "$ENG_BIN" ] || fail "nexus-browser-engine was not installed under lib/nexus/browser-engine/0.1.3"
[ -L "$TMP/one/lib/nexus/browser-engine/0.1.3/Nexus Browser Engine.app/Contents/MacOS/nexus-browser-engine-link" ] \
  || fail "nexus-browser-engine symlink was not preserved"
[ "$(cat "$TMP/one/share/nexus/web/Nexus/index.html")" = 'nsh web' ] || fail "the NSH web client was not installed"
[ "$(cat "$TMP/one/share/nexus/web/serve.mjs")" = 'nsh host' ] || fail "the NSH web host was not installed"
[ "$(cat "$TMP/attempts")" = 3 ] || fail "the TUI was downloaded $(cat "$TMP/attempts") times, not 3"
grep -q 'retrying (2/3)' "$TMP/err" || { cat "$TMP/err"; fail "a retry was not announced"; }
[ -x "$TMP/one/bin/nexus" ] || fail "the nexus command was not installed"
[ "$(cat "$TMP/one/share/nexus/sidecar/nexus_sidecar/host.py")" = 'kernel host' ] || fail "the sidecar was not installed"
[ "$(cat "$TMP/one/share/nexus/install")" = "release $VERSION" ] || fail "the kind of install was not recorded"
grep -q "uv sync --quiet --frozen --project $TMP/one/share/nexus/sidecar" "$TMP/uv.log" || fail "the sidecar environment was not built"
grep -q 'voice$' "$TMP/uv.log" && fail "the voice runtime was installed without being asked for"
grep -q 'tool uninstall' "$TMP/uv.log" && fail "a uv tool that is not installed was removed"
grep -q 'nexus voice init' "$TMP/out" || fail "voice setup hint missing"
grep -q 'nexus web' "$TMP/out" || fail "web client hint missing"
grep -q 'download both models' "$TMP/out" || fail "voice model download hint missing"
[ "$(cat "$TMP/daemon.log")" = 'daemon status' ] || fail "install started a stopped daemon"

# Quiet installs must still expose errors and stop before installing the TUI.
curl_stub 1
UV_FAIL=1
export UV_FAIL
if run "$TMP/uv-failure" > "$TMP/out" 2> "$TMP/err"; then fail "a failed Core install succeeded"; fi
unset UV_FAIL
grep -q 'uv: simulated error' "$TMP/err" || fail "Core install error was hidden"
[ ! -e "$TMP/uv-failure/bin/nexus-tui" ] || fail "a failed Core install left a TUI behind"
[ ! -e "$TMP/uv-failure/bin/nexus" ] || fail "a Core without its sidecar was installed"

# An update over Nexus 0.25 removes its uv tool, keeps the voice runtime, and a failed one leaves the old Core working.
curl_stub 1
: > "$TMP/uv.log"
mkdir -p "$TMP/update/home"
printf '{}\n' > "$TMP/update/home/voice.json"
OLD_TOOL=1
TEST_HOME="$TMP/update/home"
export OLD_TOOL TEST_HOME
run "$TMP/update" > "$TMP/out" 2> "$TMP/err" || { cat "$TMP/err"; fail "the update failed"; }
grep -q 'uv tool uninstall nexus10' "$TMP/uv.log" || fail "the uv tool of Nexus 0.25 was left behind"
grep -q 'sync .* --extra voice' "$TMP/uv.log" || fail "the update dropped the voice runtime"
curl_stub 1
printf 'mine\n' > "$TMP/update/share/nexus/sidecar/marker"
UV_FAIL=1
export UV_FAIL
if run "$TMP/update" > "$TMP/out" 2> "$TMP/err"; then fail "a failed update succeeded"; fi
unset UV_FAIL OLD_TOOL TEST_HOME
[ "$(cat "$TMP/update/share/nexus/sidecar/marker" 2>/dev/null)" = mine ] || fail "a failed update lost the working sidecar"
[ ! -e "$TMP/update/share/nexus/sidecar.old" ] || fail "a failed update left a backup behind"

# A running daemon must use the newly installed code, in stop/start order.
curl_stub 1
: > "$TMP/daemon.log"
NEXUS_TEST_DAEMON_STATE=running run "$TMP/running" > "$TMP/out" 2> "$TMP/err" || { cat "$TMP/err" "$TMP/out"; fail "running-daemon update failed"; }
[ "$(cat "$TMP/daemon.log")" = "$(printf 'daemon status\ndaemon stop\ndaemon start')" ] || fail "running daemon was not restarted in order"

# A payload that does not match SHA256SUMS must stop before uv installs anything.
cp "$REL/$CORE" "$TMP/core.orig"
printf 'tampered\n' > "$REL/$CORE"
curl_stub 1
: > "$TMP/uv.log"
if run "$TMP/checksum" > "$TMP/out" 2> "$TMP/err"; then fail "a Core with the wrong checksum was installed"; fi
mv "$TMP/core.orig" "$REL/$CORE"
grep -q 'does not match SHA256SUMS' "$TMP/err" || { cat "$TMP/err"; fail "the checksum failure was not reported"; }
[ ! -e "$TMP/checksum/bin/nexus-tui" ] || fail "a checksum failure left a TUI behind"
[ ! -s "$TMP/uv.log" ] || fail "a checksum failure still installed the Core"

# Not flaky: one 504 that never clears must stop before anything is installed.
curl_stub 0
: > "$TMP/uv.log"
if run "$TMP/two" > "$TMP/out" 2> "$TMP/err"; then fail "the install succeeded without the TUI"; fi
grep -q 'after 3 attempts' "$TMP/err" || { cat "$TMP/err"; fail "the failure did not say how many attempts were made"; }
[ ! -e "$TMP/two/bin/nexus-tui" ] || fail "a failed download left a TUI behind"
[ ! -s "$TMP/uv.log" ] || fail "a failed download still installed the Core"

# A firecrawl-local that does not match the external SHA256SUMS must stop before uv installs anything.
cp "$FCREL/$FC" "$TMP/fc.orig"
printf 'tampered\n' > "$FCREL/$FC"
curl_stub 1
: > "$TMP/uv.log"
if run "$TMP/fc-checksum" > "$TMP/out" 2> "$TMP/err"; then fail "a firecrawl-local with the wrong checksum was installed"; fi
mv "$TMP/fc.orig" "$FCREL/$FC"
grep -q "does not match firecrawl-local-builds' SHA256SUMS" "$TMP/err" \
  || { cat "$TMP/err"; fail "the firecrawl-local checksum failure was not reported"; }
[ ! -e "$TMP/fc-checksum/bin/nexus-tui" ] || fail "a firecrawl-local checksum failure left a TUI behind"
[ ! -e "$TMP/fc-checksum/bin/firecrawl-local" ] || fail "a firecrawl-local checksum failure installed the binary"
[ ! -s "$TMP/uv.log" ] || fail "a firecrawl-local checksum failure still installed the Core"

# An unavailable firecrawl-local release only warns: Nexus still installs, without the firecrawl tool.
curl_stub 1
NEXUS_FIRECRAWL_BASE="file://$TMP/no-firecrawl" run "$TMP/no-fc" > "$TMP/out" 2> "$TMP/err" \
  || { cat "$TMP/err"; fail "a missing firecrawl-local release sank the install"; }
grep -q 'firecrawl-local 0.1.1 checksums' "$TMP/err" || { cat "$TMP/err"; fail "the missing firecrawl-local release was not reported"; }
[ "$(cat "$TMP/no-fc/bin/nexus-tui")" = binary ] || fail "a missing firecrawl-local release skipped the TUI"
[ ! -e "$TMP/no-fc/bin/firecrawl-local" ] || fail "a missing firecrawl-local release installed a binary"

# A nexus-browser-engine that does not match SHA256SUMS must stop before uv installs anything.
cp "$ENGREL/$ENG" "$TMP/eng.orig"
printf 'tampered\n' > "$ENGREL/$ENG"
curl_stub 1
: > "$TMP/uv.log"
if run "$TMP/eng-checksum" > "$TMP/out" 2> "$TMP/err"; then fail "a nexus-browser-engine with the wrong checksum was installed"; fi
mv "$TMP/eng.orig" "$ENGREL/$ENG"
grep -q "does not match nexus-browser-engine's SHA256SUMS" "$TMP/err" \
  || { cat "$TMP/err"; fail "the nexus-browser-engine checksum failure was not reported"; }
[ ! -e "$TMP/eng-checksum/lib/nexus/browser-engine/0.1.3" ] || fail "a nexus-browser-engine checksum failure installed the engine"
[ ! -s "$TMP/uv.log" ] || fail "a nexus-browser-engine checksum failure still installed the Core"

# An unavailable nexus-browser-engine release only warns: Nexus still installs without it.
curl_stub 1
NEXUS_BROWSER_ENGINE_BASE="file://$TMP/no-engine" run "$TMP/no-eng" > "$TMP/out" 2> "$TMP/err" \
  || { cat "$TMP/err"; fail "a missing nexus-browser-engine release sank the install"; }
grep -q 'nexus-browser-engine 0.1.3 checksums' "$TMP/err" || { cat "$TMP/err"; fail "the missing engine release was not reported"; }
[ "$(cat "$TMP/no-eng/bin/nexus-tui")" = binary ] || fail "a missing engine release skipped the TUI"
[ ! -e "$TMP/no-eng/lib/nexus/browser-engine/0.1.3" ] || fail "a missing engine release installed an engine"

# Uninstall removes the TUI, the web bundle, firecrawl-local and browser-engine, keeping user data.
mkdir -p "$TMP/un/bin" "$TMP/un/share/nexus/web" "$TMP/un/lib/nexus/browser-engine/0.1.3" "$TMP/un/data"
mkdir -p "$TMP/un/share/nexus/sidecar"
printf 'old\n' > "$TMP/un/bin/nexus"
printf 'release v1\n' > "$TMP/un/share/nexus/install"
printf 'old\n' > "$TMP/un/bin/nexus-tui"
printf 'old\n' > "$TMP/un/bin/nexus-rune"
printf 'old\n' > "$TMP/un/bin/firecrawl-local"
printf 'old\n' > "$TMP/un/share/nexus/web/index.html"
printf 'old\n' > "$TMP/un/lib/nexus/browser-engine/0.1.3/engine"
: > "$TMP/uv.log"
UV_LOG="$TMP/uv.log" PREFIX="$TMP/un" NEXUS10_HOME="$TMP/un/data" PATH="$TMP/bin:$PATH" \
  sh "$ROOT/install.sh" --uninstall > "$TMP/out" 2> "$TMP/err" || { cat "$TMP/err"; fail "uninstall failed"; }
for left in bin/nexus share/nexus/sidecar share/nexus/install; do
  [ ! -e "$TMP/un/$left" ] || fail "uninstall left $left behind"
done
[ ! -e "$TMP/un/bin/nexus-tui" ] || fail "uninstall left nexus-tui behind"
[ ! -e "$TMP/un/bin/nexus-rune" ] || fail "uninstall left nexus-rune behind"
[ ! -e "$TMP/un/bin/firecrawl-local" ] || fail "uninstall left firecrawl-local behind"
[ ! -e "$TMP/un/share/nexus/web" ] || fail "uninstall left the web bundle behind"
[ ! -e "$TMP/un/lib/nexus/browser-engine" ] || fail "uninstall left browser-engine behind"
[ -d "$TMP/un/data" ] || fail "uninstall removed the data directory"
grep -q 'tool uninstall nexus10' "$TMP/uv.log" || fail "uninstall did not remove the nexus10 tool"
printf 'install test: ok\n'
