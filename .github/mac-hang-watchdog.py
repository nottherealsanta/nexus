#!/usr/bin/env python3
"""Loop the nx-tools test binary, alternating builds A and B, with a hang watchdog."""
import json
import os
import shutil
import signal
import subprocess
import sys
import time
from datetime import datetime

REPO = os.getcwd()
TEST_CWD = os.path.join(REPO, "nexus-core", "crates", "nx-tools")
ART = sys.argv[3] if len(sys.argv) > 3 else os.path.join(os.environ.get("RUNNER_TEMP", "/tmp"), "hang-diag")
os.makedirs(ART, exist_ok=True)
BINS = {"A": sys.argv[1], "B": sys.argv[2]}
BUDGET_S = 25 * 60
HANG_S = 90
TIMEOUT = subprocess.PIPE


def run_cmd(args, timeout=15):
    try:
        p = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout, text=True)
        return p.stdout
    except subprocess.TimeoutExpired as e:
        out = e.stdout.decode(errors="replace") if isinstance(e.stdout, bytes) else (e.stdout or "")
        return out + f"\n[TIMEOUT after {timeout}s]"
    except Exception as e:
        return f"[ERROR running {args!r}: {e}]"


def process_table():
    return run_cmd(["ps", "-Ao", "pid,ppid,stat,etime,command"], timeout=10)


def descendants(root_pid, ps_text):
    children = {}
    cmds = {}
    for line in ps_text.splitlines()[1:]:
        parts = line.strip().split(None, 4)
        if len(parts) < 5:
            continue
        try:
            pid, ppid = int(parts[0]), int(parts[1])
        except ValueError:
            continue
        children.setdefault(ppid, []).append(pid)
        cmds[pid] = (parts[2], parts[3], parts[4])
    out = []
    stack = list(children.get(root_pid, []))
    while stack:
        pid = stack.pop(0)
        out.append(pid)
        stack.extend(children.get(pid, []))
    return out, cmds


def which(name):
    found = shutil.which(name)
    if found:
        return found
    candidate = os.path.expanduser(f"~/.local/bin/{name}")
    return candidate if os.path.exists(candidate) else None


def diagnose(run_id, build, pid, elapsed, logpath):
    base = os.path.join(ART, f"hang-{run_id}")
    lines = []
    lines.append(f"=== HANG {run_id} build={build} pid={pid} elapsed={elapsed:.1f}s at {datetime.now().isoformat()} ===")
    with open(logpath, "r", errors="replace") as f:
        content = f.read()
    cases = [l for l in content.splitlines() if l.startswith("CASE ")]
    last_case = cases[-1] if cases else "(no CASE line; before loop)"
    lines.append(f"LAST CASE: {last_case}")
    tail = content.splitlines()[-25:]
    lines.append("LOG TAIL:")
    lines.extend(tail)

    ps_text = process_table()
    kids, cmds = descendants(pid, ps_text)
    lines.append(f"DESCENDANTS of {pid}: {kids}")
    lines.append("PS TABLE:")
    lines.append(ps_text)
    with open(base + ".ps.txt", "w") as f:
        f.write(ps_text)

    pids = [pid] + kids
    for target in pids:
        stat, etime, cmd = cmds.get(target, ("?", "?", "?"))
        lines.append(f"--- process {target} (parent tree of {pid}) stat={stat} etime={etime} cmd={cmd}")
        lsof = run_cmd(["lsof", "-p", str(target)], timeout=15)
        lp = f"{base}.lsof.{target}.txt"
        with open(lp, "w") as f:
            f.write(lsof)
        lines.append(f"lsof -p {target}: {len(lsof.splitlines())} lines -> {lp}")

        sample = run_cmd(["sample", str(target), "5", "-file", f"{base}.sample.{target}.txt"], timeout=25)
        if not os.path.exists(f"{base}.sample.{target}.txt"):
            with open(f"{base}.sample.{target}.txt", "w") as f:
                f.write(sample)
        lines.append(f"sample {target} (5s): {sample[:300].strip()}")

        is_python = "python" in cmd.lower() or "nexus_sidecar" in cmd
        if is_python:
            pyspy = which("py-spy")
            if pyspy:
                dump = run_cmd([pyspy, "dump", "--pid", str(target)], timeout=20)
            else:
                dump = "[py-spy not found]"
            with open(f"{base}.pyspy.{target}.txt", "w") as f:
                f.write(dump)
            lines.append(f"py-spy dump {target}:")
            lines.append(dump)
            lldb = which("lldb")
            if lldb:
                bt = run_cmd(
                    [lldb, "--batch", "-p", str(target), "-o", "thread backtrace all", "-o", "detach", "-o", "quit"],
                    timeout=30,
                )
                with open(f"{base}.lldb.{target}.txt", "w") as f:
                    f.write(bt)
                lines.append(f"lldb backtrace {target}: {len(bt.splitlines())} lines")
    report = "\n".join(lines) + "\n"
    with open(base + ".txt", "w") as f:
        f.write(report)
    print(report[:20000], flush=True)
    return report


def main():
    start = time.monotonic()
    deadline = start + BUDGET_S
    runs = {"A": 0, "B": 0}
    hangs = {"A": 0, "B": 0}
    failures = {"A": 0, "B": 0}
    durations = {"A": [], "B": []}
    hang_events = []
    build = "A"
    while time.monotonic() + 5 < deadline:
        runs[build] += 1
        run_id = f"{build}-{runs[build]}"
        logpath = os.path.join(ART, f"run-{run_id}.log")
        t0 = time.monotonic()
        with open(logpath, "wb") as logf:
            p = subprocess.Popen(
                [BINS[build], "--nocapture"],
                stdout=logf,
                stderr=subprocess.STDOUT,
                cwd=TEST_CWD,
                start_new_session=True,
            )
            timed_out = False
            while True:
                rc = p.poll()
                if rc is not None:
                    break
                elapsed = time.monotonic() - t0
                if elapsed > HANG_S:
                    timed_out = True
                    diagnose(run_id, build, p.pid, elapsed, logpath)
                    try:
                        os.killpg(os.getpgid(p.pid), signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    try:
                        p.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        pass
                    break
                time.sleep(1)
        dur = time.monotonic() - t0
        if timed_out:
            hangs[build] += 1
            hang_events.append({"build": build, "run": run_id, "duration_s": round(dur, 1)})
            print(f"RUN {run_id} HANG killed after {dur:.1f}s", flush=True)
        else:
            if p.returncode != 0:
                failures[build] += 1
                print(f"RUN {run_id} FAILED rc={p.returncode} in {dur:.1f}s (see {logpath})", flush=True)
            else:
                durations[build].append(round(dur, 2))
                print(f"RUN {run_id} ok in {dur:.1f}s ({runs[build]} {build} runs so far)", flush=True)
        build = "B" if build == "A" else "A"

    summary = {
        "budget_s": BUDGET_S,
        "elapsed_s": round(time.monotonic() - start, 1),
        "runs": runs,
        "hangs": hangs,
        "failures": failures,
        "ok_durations_s": {k: {"min": min(v) if v else None, "max": max(v) if v else None, "n": len(v)} for k, v in durations.items()},
        "hang_events": hang_events,
    }
    text = json.dumps(summary, indent=2)
    with open(os.path.join(ART, "summary.json"), "w") as f:
        f.write(text + "\n")
    with open(os.path.join(ART, "summary.txt"), "w") as f:
        f.write(
            f"elapsed {summary['elapsed_s']}s\n"
            f"runs A={runs['A']} B={runs['B']}\n"
            f"hangs A={hangs['A']} B={hangs['B']}\n"
            f"failures A={failures['A']} B={failures['B']}\n"
            f"durations {summary['ok_durations_s']}\n"
            f"hangs events {hang_events}\n"
        )
    print("SUMMARY " + text, flush=True)


if __name__ == "__main__":
    main()
