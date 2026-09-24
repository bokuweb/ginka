-- How far a polling connector has read (docs/github-issues.md §5).
--
-- `baseline` is when the channel was first polled and never moves: nothing
-- older counts, so turning a trigger on does not run over a backlog. `cursor`
-- is where the next read starts. Both are the platform's own timestamps, kept
-- as text because ISO 8601 in UTC sorts as written.
CREATE TABLE connector_cursors (
    connector TEXT NOT NULL,
    channel   TEXT NOT NULL,
    baseline  TEXT NOT NULL,
    cursor    TEXT NOT NULL,
    PRIMARY KEY (connector, channel)
);
