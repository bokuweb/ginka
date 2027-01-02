-- The pull requests being watched: news on one goes to a conversation as a
-- message. One per workspace, whose branch the pull request was opened from.
-- `seen` is what was already told, as JSON, so a restart repeats nothing.
-- A watch that ended keeps its row, with why, until the next one.
CREATE TABLE pull_request_watches (
    workspace_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    url TEXT NOT NULL,
    since INTEGER NOT NULL,
    seen TEXT NOT NULL DEFAULT '{}',
    comment_wakes INTEGER NOT NULL DEFAULT 0,
    failures INTEGER NOT NULL DEFAULT 0,
    ended TEXT
);
