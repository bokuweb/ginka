-- A conversation begun in a vendor's CLI below the workspace's root is carried
-- on there. NULL runs at the root, as every session did before.
ALTER TABLE sessions ADD COLUMN subdirectory TEXT;
