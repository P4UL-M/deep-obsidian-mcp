-- Only the worker projects newly approved assertions. Old mentions carry
-- no identity evidence. Removing an assertion removes its binding as well.
CREATE TABLE entity_subjects (
    assertion INTEGER PRIMARY KEY REFERENCES assertions(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    alias TEXT CHECK (alias IS NULL OR alias <> name)
) STRICT;
PRAGMA user_version=3;
