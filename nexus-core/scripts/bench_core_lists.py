"""Time GET /api/models and GET /api/project/{id}/worktrees against a scratch Core.

Runs in-process against this checkout's code and a scratch $NEXUS10_HOME (never the real home).
A local HTTP server answers OpenDesign's `GET /v1/models` after a delay, matching how the real
endpoint waits; the models.dev cache is a small synthetic catalog written into the scratch home.

    uv run --no-sync python scripts/bench_core_lists.py [--repo PATH] [--n 20] [--delay 0.6] [--stages]
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import statistics
import tempfile
import time
from pathlib import Path


def _percentiles(values: list[float]) -> dict[str, float]:
    values = sorted(values)
    def at(q: float) -> float:
        return values[min(len(values) - 1, round(q * (len(values) - 1)))]
    return {"p50_ms": round(statistics.median(values), 1), "p95_ms": round(at(0.95), 1), "max_ms": round(values[-1], 1)}


async def main() -> None:
    args = parse_args()

    with tempfile.TemporaryDirectory(prefix="nexus-bench-") as scratch:
        home = Path(scratch) / "home"
        nexus_home = home / "nexus10"
        nexus_home.mkdir(parents=True, mode=0o700)
        os.environ["HOME"] = str(home)
        os.environ["NEXUS10_HOME"] = str(nexus_home)
        os.environ["OPENDESIGN_API_KEY"] = "sk-bench-key"
        cache = nexus_home / "cache" / "models.dev.json"
        cache.parent.mkdir(parents=True)
        model = {"name": "Bench Model", "tool_call": True, "reasoning": True, "limit": {"context": 128000, "output": 8192},
                 "cost": {"input": 0.3, "output": 1.2, "cache_read": 0.05}, "modalities": {"input": ["text", "image"], "output": ["text"]},
                 "release_date": "2026-01-01"}
        cache.write_text(json.dumps({
            "opencode": {"models": {"deepseek-v4.1-flash": model, "glm-5": model}},
            "deepseek": {"models": {"deepseek-v4.1-flash": dict(model, name="DeepSeek")}},
            "openai": {"models": {"gpt-5": dict(model, name="GPT-5")}},
            "anthropic": {"models": {"claude-sonnet-4-5": dict(model, name="Claude")}},
        }))

        import httpx

        from nexus.llmhub import catalog, hub
        from nexus.server import build_app, make_runtime

        template = catalog.ModelInfo("opendesign", "deepseek-v4.1-flash", "deepseek-v4.1-flash", 128000, 8192,
                                     True, (), None, None, None, None)

        async def slow_discover(api_key, base_url=None, **kwargs):
            await asyncio.sleep(args.delay)  # the real endpoint waits about this long
            return [template]

        catalog.discover_opendesign = slow_discover
        rt = make_runtime()
        project = rt.open_project(args.repo)
        app = build_app(rt, token="bench", url="http://bench")
        headers = {"authorization": "Bearer bench"}
        try:
            async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://bench", headers=headers,
                                         timeout=60) as client:
                if args.stages:
                    t0 = time.perf_counter()
                    data, source = await catalog.load()
                    print(f"stage catalog.load: {(time.perf_counter() - t0) * 1000:.1f} ms ({source})")
                    t0 = time.perf_counter()
                    pids = await asyncio.to_thread(hub.connected)
                    print(f"stage connected: {(time.perf_counter() - t0) * 1000:.1f} ms ({pids})")
                    for pid in pids:
                        t0 = time.perf_counter()
                        await catalog.list_models(data, pid)
                        print(f"stage list_models({pid}): {(time.perf_counter() - t0) * 1000:.1f} ms")

                if args.spacing:
                    await spaced(client, rt, f"/api/project/{project.id}/worktrees", args)
                    return
                for url in (f"/api/project/{project.id}/worktrees", "/api/model"):
                    for _ in range(3):
                        await client.get(url)
                    samples: list[float] = []
                    for _ in range(args.n):
                        t0 = time.perf_counter()
                        response = await client.get(url)
                        samples.append((time.perf_counter() - t0) * 1000)
                        if response.status_code != 200:
                            raise SystemExit(f"{url}: HTTP {response.status_code} {response.text[:300]}")
                    if url.endswith("/worktrees"):
                        count = len(response.json()["worktrees"])
                        print(f"{url}: worktrees={count} {_percentiles(samples)}")
                    else:
                        count = len(response.json()["models"])
                        print(f"{url}: models={count} {_percentiles(samples)}")
        finally:
            await rt.shutdown()


async def spaced(client, rt, url: str, args: argparse.Namespace) -> None:
    """Calls `--spacing` seconds apart, then one right after a file change (with the watcher's event)."""
    real = asyncio.create_subprocess_exec
    git = [0]

    async def counted(*argv, **kwargs):
        git[0] += argv[0] == "git"
        return await real(*argv, **kwargs)

    asyncio.create_subprocess_exec = counted
    published: list[str] = []
    publish = rt.bus.publish

    def record(type_, data=None, **kwargs):
        published.append(type_)
        return publish(type_, data, **kwargs)

    rt.bus.publish = record

    async def call() -> tuple[float, list]:
        t0 = time.perf_counter()
        response = await client.get(url)
        response.raise_for_status()
        return (time.perf_counter() - t0) * 1000, response.json()["worktrees"]

    await call()  # the first read, not measured
    await asyncio.sleep(args.spacing)
    git[0] = 0
    started, samples = time.monotonic(), []
    for _ in range(args.n):
        elapsed, trees = await call()
        samples.append(elapsed)
        await asyncio.sleep(args.spacing)
    rate = git[0] * 60 / (time.monotonic() - started)
    print(f"{len(trees)} worktrees, {args.n} calls {args.spacing:g} s apart: {_percentiles(samples)}")
    print(f"git processes/min while polled, nothing changing: {rate:.0f}; git.changed published: {published.count('git.changed')}")
    git[0] = 0
    await asyncio.sleep(20)
    print(f"git processes in 20 s without calls: {git[0]}")
    before = published.count("git.changed")
    target = Path(trees[-1]["path"])
    (target / "bench-change").write_text("x")
    rt.bus.publish("files.changed", {"project_id": "bench", "workspace": str(target), "source": "disk"}, durable=False)
    elapsed, trees = await call()
    shown = next(t["dirty"] for t in trees if t["path"] == str(target))
    print(f"call right after a file change: {elapsed:.1f} ms, changed worktree dirty={shown}")
    if not shown:
        t0 = time.perf_counter()
        while published.count("git.changed") == before and time.perf_counter() - t0 < 30:
            await asyncio.sleep(0.01)
        waited = (time.perf_counter() - t0) * 1000
        elapsed, trees = await call()
        shown = next(t["dirty"] for t in trees if t["path"] == str(target))
        print(f"git.changed {waited:.0f} ms later; reload: {elapsed:.1f} ms, dirty={shown}")
        await asyncio.sleep(5)
        print(f"git.changed after the change, 5 s later: {published.count('git.changed') - before}")
    (target / "bench-change").unlink()


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", default=str(Path(__file__).resolve().parents[2]))
    parser.add_argument("--n", type=int, default=20)
    parser.add_argument("--delay", type=float, default=0.6)
    parser.add_argument("--spacing", type=float, default=0.0)
    parser.add_argument("--stages", action="store_true")
    return parser.parse_args()


if __name__ == "__main__":
    asyncio.run(main())
