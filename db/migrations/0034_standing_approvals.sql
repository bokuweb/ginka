-- What the user said an agent may always do in a project without asking.
-- `subject` is the whole of it, never a pattern: the exact command as the
-- agent sent it, or the name of one of Ginka's own tools.
CREATE TABLE standing_approvals (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    project    TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
    agent      TEXT NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('command', 'tool')),
    subject    TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (project, agent, kind, subject)
);
