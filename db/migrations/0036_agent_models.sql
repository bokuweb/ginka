-- The models an agent last said it offers, for agents that say so only once a
-- conversation is open. `models` is the protocol's list as JSON.
CREATE TABLE agent_models (
    agent   TEXT PRIMARY KEY,
    models  TEXT NOT NULL
) STRICT;
