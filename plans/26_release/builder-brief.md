# Rules for every builder on 26/rust-core

Work only in `/Users/santa/repos/wt/26-rust-core`. Read [README.md](README.md) and `nexus-core/crates/README.md` first.

**The job.** Port the named Python modules completely. The Python source is the specification and its tests are the
acceptance cases. Same behavior, same names where sensible, same JSON keys in the same order, same limits, same error
texts (clients and models see them).

**Porting rules**

- No `todo!()`, `unimplemented!()`, stub returns, silently ignored errors or "later" comments. If something cannot be
  ported, return a clear error to the caller **and** list it in your return. A stated gap is fine; a hidden one is not.
- No behavior changes, features or refactors beyond what Rust needs. Port the comments that explain why.
- Never block an async worker thread: file, process and SQLite work of any size goes through `spawn_blocking` or the
  store's threads. Never hold a sync lock across an await.
- Never panic on external input: no `unwrap` or `expect` on data from files, network, models or the database, and no
  slicing of strings at unchecked byte offsets. Python counts characters, not bytes: keep limits the same.
- Port the tests that state behavior, not the ones about Python internals. Keep test files in proportion. Do not
  weaken or skip a case to make it pass; report it.

**Boundaries**

- Edit only the crates you own. Need a change in another crate: small and additive in `nx-base` or `nx-types` is
  allowed (commit it on its own, straight away); anything else, report it.
- Never edit `nexus-core/nexus/`, `nexus-core/tests/`, `nexus-core/parity/` or `plans/`.
- Never touch the real `~/.nexus`, never contact a real provider, never spend money, never stop a process you did not
  start. Tests use temporary directories and port 0.
- Do not use destructive Git commands. Other builders have uncommitted work in this worktree: no stash, reset,
  checkout, clean or `git add -A`. Commit only your paths, `git commit -m "..." -- <paths>`, early and often.

**Builds: time and disk**

- You are given a lane. Export `CARGO_TARGET_DIR=/Users/santa/repos/wt/26-rust-core/nexus-core/target/lane-<x>` and
  `CARGO_BUILD_BUILD_DIR` to the same path, in every cargo command. Never create another build folder.
- Use `-j 4` and always `-p <crate>`: `cargo check` while writing, `cargo test` when a module is done. Never `--release`,
  never `--workspace`.
- Tests live in the crate; at most one integration test binary per crate. No test may sleep for a fixed time to wait
  for something; the crate's whole test run should stay under about 15 seconds.
- New dependency: only if it saves real work, minimal features, in your own crate's Cargo.toml.

**Done when** every public function of the modules is ported, `cargo test -p` and
`cargo clippy -p <crate> --all-targets -- -D warnings` pass, and the work is committed.

**Return** (short): commit hashes; real test and clippy output lines; a table of Python module to Rust module; the public
API other crates will call (signatures); every gap or difference from Python, including ones you think are harmless.
