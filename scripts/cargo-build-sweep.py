#!/usr/bin/env python3
"""Keep Cargo's shared build folders (~/.cargo/build/*) and this repository's Core build folders small.

`cargo sweep` cannot do this: it looks for a project's `target/`, and the shared `build.build-dir`
has none. Every worktree gets its own hash for the workspace crates, so abandoned worktrees leave
a pile of units behind. This script removes the least recently built units first until the
folders fit the cap. Cargo rebuilds anything it removes.

Core keeps its own build folder in each worktree (nexus-core/target/build). The main checkout's is trimmed to
--core-max-size, Core's own crates first; a linked worktree's is removed once nothing was built there for --core-idle.
Binaries in nexus-core/target/debug and release stay.

  cargo-build-sweep.py [--max-size 40G] [--min-age 2h] [--dry-run] [--root DIR]
                       [--core-max-size 12G] [--core-idle 24h]
  cargo-build-sweep.py install [--every 6h] [--max-size 40G]   run it from launchd
  cargo-build-sweep.py uninstall

A profile folder with a build running (Cargo holds its `.cargo-build-lock`) is skipped, and
units built within --min-age are never removed.
"""
from __future__ import annotations

import argparse
import fcntl
import os
import plistlib
import shutil
import subprocess
import sys
import time
from pathlib import Path

LABEL = "build.nexus.cargo-build-sweep"
UNITS = {"1": 1, "k": 1 << 10, "m": 1 << 20, "g": 1 << 30, "t": 1 << 40}
TIMES = {"s": 1, "m": 60, "h": 3600, "d": 86400}


def parse(text: str, units: dict[str, int], what: str) -> int:
    t = text.strip().lower().rstrip("b")
    unit = t[-1:] if t[-1:] in units and t[-1:].isalpha() else None
    number = t[:-1] if unit else t
    try:
        return int(float(number) * units[unit or next(iter(units))])
    except (ValueError, KeyError):
        sys.exit(f"bad {what}: {text!r}")


def disk_size(path: Path) -> int:
    total = 0
    for base, dirs, files in os.walk(path):
        for name in dirs + files:
            try:
                total += os.lstat(os.path.join(base, name)).st_blocks * 512
            except OSError:
                pass
    return total


def last_built(path: Path) -> float:
    """Newest change to a unit: the folder itself or its fingerprint/out children."""
    newest = 0.0
    for p in (path, path / "fingerprint", path / "out"):
        try:
            newest = max(newest, p.stat().st_mtime)
        except OSError:
            pass
    return newest


def profile_dirs(root: Path):
    for first in sorted(root.iterdir()):
        if not first.is_dir():
            continue
        for candidate in [first, *sorted(p for p in first.iterdir() if p.is_dir())]:
            if any((candidate / d).is_dir() for d in ("build", "incremental", "deps", ".fingerprint")):
                yield candidate


def units_of(profile: Path):
    build = profile / "build"
    if build.is_dir():
        for crate in build.iterdir():
            if not crate.is_dir():
                continue
            if (crate / "fingerprint").is_dir() or (crate / "out").is_dir():
                yield crate  # old layout: build/<crate>-<hash>/
                continue
            for unit in crate.iterdir():
                if unit.is_dir():
                    yield unit  # build/<crate>/<hash>/{fingerprint,out}
    for sub in ("incremental", "deps", ".fingerprint"):
        d = profile / sub
        if d.is_dir():
            yield from d.iterdir()


def worktrees(repo: Path) -> list[Path]:
    """The repository's worktrees, the main one first; empty outside a Git checkout."""
    out = subprocess.run(["git", "-C", str(repo), "worktree", "list", "--porcelain"], capture_output=True, text=True)
    return [Path(line[len("worktree "):]) for line in out.stdout.splitlines() if line.startswith("worktree ")]


def core_crates(repo: Path) -> set[str]:
    crates = repo / "nexus-core" / "crates"
    return {p.name for p in crates.iterdir()} if crates.is_dir() else set()


def newest_build(build: Path) -> float:
    """When a unit was last built in this build folder; 0 when there is none."""
    if not build.is_dir():
        return 0.0
    return max((last_built(unit) for profile in profile_dirs(build) for unit in units_of(profile)), default=0.0)


def remove_build(build: Path, dry_run: bool) -> None:
    """Remove a whole build folder, unless Cargo is using one of its profiles."""
    handles = []
    try:
        for lock_path in [*build.glob("*/.cargo-build-lock"), *build.glob("*/*/.cargo-build-lock")]:
            handles.append(open(lock_path, "a+"))
            fcntl.flock(handles[-1], fcntl.LOCK_EX | fcntl.LOCK_NB)
        print(f"{build}: {'would remove' if dry_run else 'removed'} {disk_size(build) / (1 << 30):.1f} GiB, not in use")
        if not dry_run:
            shutil.rmtree(build, ignore_errors=True)
    except OSError:
        print(f"{build}: skipped, a build is running")
    finally:
        for handle in handles:
            handle.close()


def sweep_core(repo: Path, max_size: int, min_age: int, idle: int, dry_run: bool) -> None:
    for i, tree in enumerate(worktrees(repo)):
        build = tree / "nexus-core" / "target" / "build"
        if not build.is_dir():
            continue
        if i == 0:
            sweep(build, max_size, min_age, dry_run, first=core_crates(tree))
        elif time.time() - newest_build(build) >= idle:
            remove_build(build, dry_run)


def sweep(root: Path, max_size: int, min_age: int, dry_run: bool, first: set[str] = frozenset()) -> int:
    """Trim `root` to `max_size`, oldest units first. Incremental caches and units of the `first` crates, which pile up
    as their sources change, go before any other crate."""
    if not root.is_dir():
        print(f"nothing to sweep: {root} does not exist")
        return 0
    now = time.time()
    units = []
    for profile in profile_dirs(root):
        for unit in units_of(profile):
            try:
                size = disk_size(unit) if unit.is_dir() else unit.lstat().st_blocks * 512
            except OSError:
                continue
            units.append((last_built(unit) if unit.is_dir() else unit.lstat().st_mtime, size, unit, profile))
    total = sum(u[1] for u in units)
    gib = lambda n: f"{n / (1 << 30):.1f} GiB"
    print(f"{root}: {gib(total)} in {len(units)} units, cap {gib(max_size)}")
    if total <= max_size:
        return 0

    excess = total - max_size

    def order(entry):
        built, _, unit, _ = entry
        return bool(first) and unit.parent.name != "incremental" and unit.parent.name not in first, built

    locks: dict[Path, object] = {}
    freed = removed = 0
    for built, size, unit, profile in sorted(units, key=order):
        if freed >= excess:
            break
        if now - built < min_age:
            continue
        if profile not in locks:
            lock_path = profile / ".cargo-build-lock"
            handle = open(lock_path, "a+") if lock_path.exists() else None
            try:
                if handle:
                    fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError:
                print(f"  skipping {profile.relative_to(root)}: a build is running")
                handle = False
            locks[profile] = handle
        if locks[profile] is False:
            continue
        if not dry_run:
            shutil.rmtree(unit, ignore_errors=True) if unit.is_dir() else unit.unlink(missing_ok=True)
        freed += size
        removed += 1
    for handle in locks.values():
        if handle:
            handle.close()
    verb = "would remove" if dry_run else "removed"
    print(f"  {verb} {removed} units, {gib(freed)}")
    return freed


def plist_path() -> Path:
    return Path.home() / "Library" / "LaunchAgents" / f"{LABEL}.plist"


def install(every: int, max_size: str) -> None:
    script = Path(__file__).resolve()
    log = Path.home() / "Library" / "Logs" / "nexus-cargo-build-sweep.log"
    plist = {
        "Label": LABEL,
        "ProgramArguments": ["/usr/bin/python3", str(script), "--max-size", max_size],
        "StartInterval": every,
        "RunAtLoad": True,
        "ProcessType": "Background",
        "LowPriorityIO": True,
        "Nice": 10,
        "StandardOutPath": str(log),
        "StandardErrorPath": str(log),
    }
    path = plist_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(plistlib.dumps(plist))
    uid = str(os.getuid())
    subprocess.run(["launchctl", "bootout", f"gui/{uid}/{LABEL}"], capture_output=True)
    result = subprocess.run(["launchctl", "bootstrap", f"gui/{uid}", str(path)], capture_output=True, text=True)
    if result.returncode:
        sys.exit(f"launchctl bootstrap failed: {result.stderr.strip()}")
    print(f"installed {path}: every {every // 3600}h, cap {max_size}; log {log}")


def uninstall() -> None:
    subprocess.run(["launchctl", "bootout", f"gui/{os.getuid()}/{LABEL}"], capture_output=True)
    plist_path().unlink(missing_ok=True)
    print("uninstalled")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("command", nargs="?", choices=["sweep", "install", "uninstall"], default="sweep")
    ap.add_argument("--max-size", default="40G", help="keep ~/.cargo/build under this size (default 40G)")
    ap.add_argument("--min-age", default="2h", help="never remove units built more recently (default 2h)")
    ap.add_argument("--every", default="6h", help="install: how often launchd runs it (default 6h)")
    ap.add_argument("--dry-run", "-n", action="store_true")
    ap.add_argument("--root", type=Path, default=None, help="sweep only this build folder (default: $CARGO_HOME/build and Core's)")
    ap.add_argument("--core-max-size", default="12G", help="keep the main checkout's Core build folder under this (default 12G)")
    ap.add_argument("--core-idle", default="24h", help="remove a worktree's Core build folder unused this long (default 24h)")
    args = ap.parse_args()

    if args.command == "install":
        install(parse(args.every, TIMES, "--every"), args.max_size)
    elif args.command == "uninstall":
        uninstall()
    else:
        root = args.root or Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "build"
        min_age = parse(args.min_age, TIMES, "--min-age")
        sweep(root, parse(args.max_size, UNITS, "--max-size"), min_age, args.dry_run)
        if args.root is None:
            sweep_core(Path(__file__).resolve().parents[1], parse(args.core_max_size, UNITS, "--core-max-size"), min_age,
                       parse(args.core_idle, TIMES, "--core-idle"), args.dry_run)


if __name__ == "__main__":
    main()
