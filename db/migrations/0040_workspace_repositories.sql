-- The worktrees a workspace has of its project's other repositories, each a
-- checkout of its own beside the workspace's. One of the project's folders
-- without a row here is worked in where it is.
CREATE TABLE workspace_repositories (
    project_name   TEXT NOT NULL,
    workspace_name TEXT NOT NULL,
    -- Names the repository in the workspace's ids (`<workspace>@<name>`);
    -- a slug, set once.
    name           TEXT NOT NULL,
    -- The project's folder the worktree is of.
    folder         TEXT NOT NULL,
    path           TEXT NOT NULL,
    -- The branch to check out again, and the commit it was on should it be
    -- gone by then, when a cleanup removed the worktree.
    branch         TEXT NOT NULL,
    head           TEXT,
    PRIMARY KEY (project_name, workspace_name, name),
    FOREIGN KEY (project_name, workspace_name)
        REFERENCES worktrees (project_name, name) ON DELETE CASCADE
) STRICT;
CREATE INDEX workspace_repositories_path ON workspace_repositories (path);
-- The checkpoint of the workspace itself that this one, of another of its
-- repositories, was taken with. Undo and restore take them together.
ALTER TABLE checkpoints ADD COLUMN part_of TEXT REFERENCES checkpoints (id) ON DELETE CASCADE;
CREATE INDEX checkpoints_part_of ON checkpoints (part_of);
