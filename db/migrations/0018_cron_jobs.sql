-- Prompts and commands run on a schedule (docs/cron.md).
--
-- `target` is a project name or a workspace id, as `scope` says. Neither is a
-- foreign key, like every other table here: a job whose project is gone stays
-- and says why it cannot run.
CREATE TABLE cron_jobs (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    schedule    TEXT NOT NULL,
    scope       TEXT NOT NULL,
    target      TEXT NOT NULL,
    via         TEXT NOT NULL,
    body        TEXT NOT NULL,
    agent       TEXT NOT NULL,
    model       TEXT,
    access_mode TEXT NOT NULL,
    enabled     INTEGER NOT NULL,
    -- Unix seconds. NULL while paused.
    next_run    INTEGER
);

CREATE TABLE cron_runs (
    id       TEXT PRIMARY KEY,
    job      TEXT NOT NULL REFERENCES cron_jobs (id) ON DELETE CASCADE,
    at       INTEGER NOT NULL,
    state    TEXT NOT NULL,
    detail   TEXT,
    session  TEXT,
    terminal TEXT,
    ended_at INTEGER
);

CREATE INDEX cron_runs_by_job ON cron_runs (job, at);
