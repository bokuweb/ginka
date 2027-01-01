-- When the user last brought a workspace into view: made it, restored it,
-- woke it or took its pin off. The archiving rules count from here or from
-- its last conversation, whichever is later; NULL is not known.
ALTER TABLE worktrees ADD COLUMN active_at INTEGER;
-- Whether a rule archived it. A message brings such a one back; what the
-- user archived stays until they restore it.
ALTER TABLE worktrees ADD COLUMN archived_by_rule INTEGER NOT NULL DEFAULT 0;
