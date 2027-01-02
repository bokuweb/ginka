-- The setup commands of a repository that the user allowed to run, as a JSON
-- array of the command lines. Any others in its file are asked about first.
CREATE TABLE trusted_setups (
    folder   TEXT PRIMARY KEY,
    commands TEXT NOT NULL
) STRICT;
-- New worktrees whose repository's setup has not run, because the user has
-- not been asked yet.
CREATE TABLE waiting_setups (
    project_name   TEXT NOT NULL,
    workspace_name TEXT NOT NULL,
    folder         TEXT NOT NULL,
    PRIMARY KEY (project_name, workspace_name, folder),
    FOREIGN KEY (project_name, workspace_name)
        REFERENCES worktrees (project_name, name) ON DELETE CASCADE
) STRICT;
