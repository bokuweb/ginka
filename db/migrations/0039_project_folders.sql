-- The other folders a project's agents may read and change, as a JSON array of
-- paths. Worktrees, git and checkpoints stay with the project's own folder.
ALTER TABLE projects ADD COLUMN folders TEXT NOT NULL DEFAULT '[]';
