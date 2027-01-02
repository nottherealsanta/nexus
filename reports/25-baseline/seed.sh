#!/usr/bin/env bash
# Seed an isolated Nexus Core and a scratch workspace for the 0.25 baseline
# screenshots. No provider calls, no real ~/.nexus, no `nexus migrate`.
#   reports/25-baseline/seed.sh <root> [port]
# Writes <root>/env (sourced by capture.sh) and starts one Core; stop it with
#   reports/25-baseline/seed.sh <root> stop
# Environment: NEXUS_PORT (default 47925), NEXUS_CORE_DIR (default ../../nexus-core).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
prime="$(cd "$here/../.." && pwd)"
core="${NEXUS_CORE_DIR:-$prime/nexus-core}"
root="${1:?usage: seed.sh <root> [port]}"
port="${2:-${NEXUS_PORT:-47925}}"
nexus() { (cd "$core" && NEXUS10_HOME="$root/home" NEXUS_PORT="$port" .venv/bin/nexus "$@"); }

if [ "${2:-}" = "stop" ]; then
  nexus daemon stop || true
  exit 0
fi

for free in $(lsof -nP -iTCP:"$port" -sTCP:LISTEN 2>/dev/null | awk 'NR>1{print $2}'); do
  echo "seed.sh: port $port is held by pid $free; choose another" >&2
  exit 2
done

rm -rf "$root/home" "$root/ws"
mkdir -p "$root/home"
chmod 700 "$root/home"
printf '[ui]\nonboarded = true\n\n[manager]\nenabled = true\n' > "$root/home/config.toml"

ws="$root/ws/demo"
mkdir -p "$ws/src/widgets" "$ws/docs" "$ws/assets"
cat > "$ws/README.md" <<'EOF'
# Baseline workspace

A small project for paired Rune / TUI screenshots.
EOF
cat > "$ws/src/main.rs" <<'EOF'
mod widgets;

fn main() {
    let config = Config::default();
    println!("hello from {}", config.name);
    for item in widgets::all() {
        println!("widget: {}", item);
    }
}

#[derive(Debug)]
struct Config {
    name: String,
    retries: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self { name: "demo".into(), retries: 3 }
    }
}
EOF
cat > "$ws/src/widgets/mod.rs" <<'EOF'
pub fn all() -> Vec<&'static str> {
    vec!["button", "label", "slider"]
}
EOF
cat > "$ws/src/widgets/button.rs" <<'EOF'
pub struct Button {
    pub label: String,
}

impl Button {
    pub fn new(label: &str) -> Self {
        Self { label: label.to_owned() }
    }
}
EOF
cat > "$ws/docs/notes.md" <<'EOF'
# Notes

A short document with a paragraph and a list.

- first item
- second item
EOF
cp "$prime/plans/complete/25-release/19-rune-ux.md" "$ws/docs/19-rune-ux.md"
ffmpeg -loglevel error -y -f lavfi -i testsrc=size=640x360:rate=1 -frames:v 1 "$ws/assets/screenshot.png"
ffmpeg -loglevel error -y -f lavfi -i testsrc=size=320x180:rate=15 -t 2 -pix_fmt yuv420p -movflags +faststart "$ws/assets/clip.mp4"

git -C "$ws" init -q
git -C "$ws" add -A
git -C "$ws" -c user.email=baseline@example.invalid -c user.name=baseline commit -qm initial
printf '\n// baseline edit: leave a modification for Git status\n' >> "$ws/src/main.rs"
cat > "$ws/src/scratch.rs" <<'EOF'
pub fn scratch() -> u32 {
    42
}
EOF

nexus daemon start >/dev/null
token=$(python3 -c "import json;print(json.load(open('$root/home/daemon.json'))['token'])")
api() { curl -sf -X POST -H "Authorization: Bearer $token" -H 'Content-Type: application/json' -H "Idempotency-Key: baseline-$2" -d "$3" "http://127.0.0.1:$port$1"; }
field() { python3 -c "import sys,json;print(json.load(sys.stdin)['id'])"; }
project=$(api /api/project p1 "{\"path\":\"$ws\",\"name\":\"demo\"}" | field)
session=$(api /api/session s1 "{\"project\":\"$project\",\"title\":\"Refactor the loader\"}" | field)

nexus daemon stop >/dev/null
(cd "$core" && NEXUS10_HOME="$root/home" .venv/bin/python \
  "$prime/nexus-tui/tools/webterm/seed_messages.py" "$session")
nexus daemon start >/dev/null

printf 'BASELINE_ROOT=%s\nBASELINE_HOME=%s\nBASELINE_PORT=%s\nBASELINE_WS=%s\nBASELINE_PROJECT=%s\nBASELINE_SESSION=%s\n' \
  "$root" "$root/home" "$port" "$ws" "$project" "$session" > "$root/env"
echo "seeded; env in $root/env"
