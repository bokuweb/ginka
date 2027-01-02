# Performance

The budgets, and the rules that keep them, are `docs/roadmap.md` §6.2. This is
how the hot paths are measured and what has been found there.

## Measuring

Two examples time the hot paths without a window, an agent or a network:

```bash
cargo run --release -p ginka-daemon --example hot_paths        # or: -- append | fork | publish | checkpoint
cargo run --release -p ginka-ui --example transcript_frames
```

Neither asserts a time. Run one before and after a change, on the same machine.
To see where the time goes, build with `CARGO_PROFILE_RELEASE_DEBUG=1` and run
the binary in `target/release/examples/` under `perf record -g` or Instruments;
for git, set `GIT_TRACE_PERFORMANCE=1`.

They do not cover layout and painting, cold start, idle CPU or memory: those
budgets still need measuring in the running app.

## What was found

2027-01-02, on a four-core Linux VM:

| Path | Before | After | What it was |
| --- | --- | --- | --- |
| Snapshot before a turn, 20,000 files | 490–1,215 ms | 110–157 ms | Every file read and hashed again |
| Checkpoint after a turn, 20,000 files | 930–1,350 ms | 195–230 ms | The same, for both of its snapshots |
| Fork of a 20,000-event transcript | 850 ms | 87 ms | Two commits per copied event |
| Storing one streamed event | 40–43 µs | 32–34 µs | Two commits, each statement parsed anew |
| Counting a session's turns, 20,000 events | 5.9 ms | 3.0 ms | JSON parsed for every event |
| Prompt outline, 300 prompts, per frame | 650 µs | a count | Every label built while the list is closed; open, 80–110 µs |
| File links in one visible 6 KB answer, per frame | 122 µs | 0.2 µs | Unchanged text scanned on every frame |
| Position of one visible prompt, per frame | 12 µs | < 0.1 µs | A walk over the whole transcript |

The turn-end checkpoint also ran git while holding the database connection, so
every request and every other agent's output waited for it. Git now runs with
the connection free.

## Rules these left behind

- **Start a scratch index from the worktree's own.** `git read-tree` without
  `--reset`, or into an empty index, records no file times, so the next
  `git add` reads and hashes the whole repository
  (`Checkpoints::snapshot_tree`). In a worktree git has not refreshed yet, the
  files written in the same second as its index are still read once more; the
  daemon's status poll refreshes it.
- **No git under the database connection.** Split a path that needs both into
  a git half and a database half, as `checkpoint::capture_all` and
  `checkpoint::store` are.
- **One transaction per logical write.** In autocommit each statement is a
  commit of its own.
- **Build nothing for a closed panel.** A closure given to `then` is only as
  lazy as what was computed before it.
- **Cache what a visible row derives from its text**, checked against the text
  (`transcript::LinkedAnswers`): a row is drawn on every frame, not when it
  changes.
