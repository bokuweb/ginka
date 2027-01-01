-- Prompts put aside to be sent later, in any conversation. Newest comes back
-- first. Attachments are named in the text, as they are in a sent prompt.
CREATE TABLE prompt_stash (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    text       TEXT NOT NULL,
    stashed_at INTEGER NOT NULL
);
