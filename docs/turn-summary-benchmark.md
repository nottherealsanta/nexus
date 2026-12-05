# Turn-summary load and render-replay measurements

How to measure the TUI's session-open cost and draw cost on a scratch home. Never point either command at `~/.nexus`.

## Session open (turn summaries)

Seeds one 40-turn session (160 messages, about 30 600 mixed events) in a throwaway home, starts its Core, then runs
the TUI three times against it:

```sh
cd nexus-tui
cargo build --release
tools/bench.sh <scratch>/bench 40 3     # seeds <scratch>/bench/home once (tools/bench_seed.py)
```

`--bench WxH` opens the most recent session and reports time until stored history is applied, time to the first full
frame, RSS after that frame, and `render_buffer` time over 400 scrolling frames. The first run after seeding is cold.
Compare the same machine and release build; session-open cost should follow the summaries, not history length.

## Render replay

`--bench WxH --replay` is a deterministic in-memory stream through the same frame policy and timeline cache as the
interactive loop; it needs no Core, PTY or seeded home beyond a valid `NEXUS10_HOME`:

```sh
cargo build --release
mkdir -p <scratch>/replay-home && touch <scratch>/replay-home/.nexus10-home
NEXUS10_HOME=<scratch>/replay-home NEXUS_TUI_NO_START=1 NEXUS10_REDUCED_MOTION=1 \
  target/release/nexus-tui --dark --bench 160x48 --replay
NEXUS_TUI_REPLAY_MESSAGES=1000 ...          # heavy history
NEXUS_TUI_REPLAY_TOOLS=1 ...                # long diffs, high detail
```

It prints first-frame, timeline-build, burst and paced draw times, applied-event rate, cache hits/misses, CPU and RSS.
The replay measures scheduling, layout and paint only, not terminal output or input latency; keep a scratch-Core PTY
run for the end-to-end check.
