-- How many rate-limit resets a login has earned and not spent. NULL where the
-- provider did not say.
ALTER TABLE plan_snapshots ADD COLUMN reset_credits INTEGER;
