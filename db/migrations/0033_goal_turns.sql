-- How many more turns a goal may start by itself. 0 is a goal that is carried
-- along but waits to be resumed, which is what every goal set before this was.
ALTER TABLE session_goals ADD COLUMN turns_left INTEGER NOT NULL DEFAULT 0;
