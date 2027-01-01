-- When a workspace was archived. The cleanup rule counts from here; what was
-- archived before this was recorded counts from now.
ALTER TABLE worktrees ADD COLUMN archived_at INTEGER;
UPDATE worktrees SET archived_at = unixepoch() WHERE archived;
-- When the rule removed the worktree's folder. Git no longer lists such a
-- one, so the row is all that says the workspace is there to be restored,
-- from `branch` or, should that be gone, `head`.
ALTER TABLE worktrees ADD COLUMN cleaned_at INTEGER;
