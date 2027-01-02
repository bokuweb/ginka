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
| Checkpoint after a turn, 20,000 files | 500–790 ms | 63–91 ms | Every file read and hashed again |
| Fork of a 20,000-event transcript | 750 ms | 83 ms | Two commits per copied event |
| Storing one streamed event | 37 µs | 26 µs | Two commits, each statement parsed anew |
| Counting a session's turns, 20,000 events | 5.9 ms | 2.9 ms | JSON parsed for every event |
| Prompt outline, 300 prompts, per frame | 650 µs | a count | Every label built while the list is closed; open, 80 µs |
| File links in one visible 6 KB answer, per frame | 124 µs | 0.1 µs | Unchanged text scanned on every frame |
| Position of one visible prompt, per frame | 12 µs | < 0.1 µs | A walk over the whole transcript |

The turn-end checkpoint also ran git while holding the database connection, so
every request and every other agent's output waited for it. Git now runs with
the connection free.

The snapshot before a turn had been failing in every linked worktree, which is
what every workspace Ginka creates is: it put its index under `.git/`, and
there `.git` is a file. It works now, and so costs what the one after a turn
costs, before the agent's first line is read.

## Rules these left behind

- **Start a scratch index from the worktree's own.** `git read-tree HEAD` into
  an empty index records no file times, so the next `git add` reads and hashes
  the whole repository (`git::snapshot_tree`). In a worktree git has not
  refreshed yet, the files written in the same second as its index are still
  read once more; the daemon's status poll refreshes it.
- **No git under the database connection.** Split a path that needs both into
  a git half and a database half, as `checkpoint::snapshot` and
  `checkpoint::record` are.
- **One transaction per logical write.** In autocommit each statement is a
  commit of its own.
- **Build nothing for a closed panel.** A closure given to `then` is only as
  lazy as what was computed before it.
- **Cache what a visible row derives from its text**, checked against the text
  (`transcript::LinkedAnswers`): a row is drawn on every frame, not when it
  changes.
