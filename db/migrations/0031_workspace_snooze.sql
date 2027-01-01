-- Until when a workspace is put aside, in Unix seconds; the largest integer
-- means until it is woken. Presentation state owned by Ginka, like `archived`.
ALTER TABLE worktrees ADD COLUMN snoozed_until INTEGER;
