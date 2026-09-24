# Scheduled jobs

**Status: implemented, apart from the window.** The expression is `ginka-core::schedule`, storage and the rules about time are `ginka-core::cron`, running is `ginka-core::service::cron`, and the daemon's own clock drives it. `ginka cron` and the `ginka_cron_*` tools are the clients. The window does not list jobs yet; the sessions and terminals they start appear in it like any other.

## 1. What a job is

A name, a schedule, where it runs, and what it runs.

- **Schedule** — five cron fields (`minute hour day-of-month month day-of-week`) with `*`, lists, ranges, steps and English names, or `@hourly`, `@daily`, `@weekly`, `@monthly`. When both day fields are restricted, a day matching either counts, as in every cron. A schedule that never comes round, such as 30 February, is refused when saved.
- **Scope** — a project, meaning its own checkout, or one workspace.
- **Via** — `chat` asks an agent in a new conversation each time; `terminal` runs a shell command in a terminal.
- **Access mode** — what the agent may touch. `ask` unless set, as for any session.

## 2. Time

1. **Local time**, the daemon host's: "nine on weekdays" means nine where the reader is. A time the clocks skip in spring runs the same distance after the gap; one they repeat in autumn runs once.
2. **Only while the daemon runs.** Nothing wakes the machine.
3. **Late by more than ten minutes is missed, not run.** A laptop opened in the afternoon does not start the morning's job; the history says `missed`. Within ten minutes it runs, once, however many times came round.
4. **The next time is stored before the run starts**, so a job that brings the daemon down is not the first thing the next daemon does.

## 3. Runs

1. **Runs of one job never overlap.** While one is going the next is `skipped`. An agent waiting for an answer counts as going, so a question nobody answers holds the job until it is answered or the session is cancelled.
2. **A conversation's outcome is its session's**: finished is `succeeded`, failed and cancelled are `failed`.
3. **A command's outcome is its exit status**, written to `~/.ginka/cron/<run>` and removed once read. The terminal stays open afterwards so the output can be read, and closes when the job next starts.
4. **The last fifty runs are kept**, and consecutive skips or misses are one line.
5. **Removing or pausing a job does not stop what it started.**

`ginka cron run` runs a job now, paused or not, under the same no-overlap rule, and leaves its schedule alone.

## 4. Using it

```sh
ginka cron add "Morning review" "0 9 * * 1-5" --project comet \
  --prompt "Review yesterday's commits and list what is risky" --access read-only
ginka cron add "Nightly tests" "0 2 * * *" --workspace comet/main --shell "cargo test --workspace"
ginka cron list
ginka cron history <id>
ginka cron pause|resume|run|remove <id>
```

An agent can save a job over MCP. It outlives the session that made it, which is why the tool says to do so only when the reader asked.

## 5. Not here

- A window for the jobs.
- A new worktree per run. A project job shares the project's checkout with whoever is working in it; a job that edits files belongs in a workspace of its own.
- One-shot reminders, and triggers other than time (`docs/github-issues.md` is the one for issues).
