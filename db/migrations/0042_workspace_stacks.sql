-- Workspaces whose branch is stacked on another branch: their diff and pull
-- request are against it, and they are rebased when it moves. It holds only
-- while `branch` is what the workspace has checked out.
CREATE TABLE workspace_stacks (
    project_name   TEXT NOT NULL,
    workspace_name TEXT NOT NULL,
    branch         TEXT NOT NULL,
    parent         TEXT NOT NULL,
    -- The parent's commit the branch was last put on, which is where its own
    -- commits begin should the parent be rewritten or go.
    parent_commit  TEXT NOT NULL,
    PRIMARY KEY (project_name, workspace_name),
    FOREIGN KEY (project_name, workspace_name)
        REFERENCES worktrees (project_name, name) ON DELETE CASCADE
) STRICT;
