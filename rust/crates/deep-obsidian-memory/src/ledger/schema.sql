-- Version 1. Keys from the sender are opaque and local to the destination.
-- Public references are independently minted at the server.
CREATE TABLE messages (
    vault TEXT NOT NULL,
    actor TEXT NOT NULL,
    message_key BLOB NOT NULL,
    source TEXT NOT NULL,
    speaker TEXT NOT NULL CHECK (speaker IN ('user', 'assistant_final')),
    head TEXT, -- NULL is a permanent replay barrier after erasure
    PRIMARY KEY (vault, source),
    UNIQUE (vault, actor, message_key)
) STRICT;

CREATE TABLE revisions (
    vault TEXT NOT NULL,
    source TEXT NOT NULL,
    revision TEXT NOT NULL,
    revision_key BLOB NOT NULL,
    parent TEXT,
    observed_at INTEGER NOT NULL,
    recorded_at INTEGER NOT NULL DEFAULT (unixepoch()),
    excerpt TEXT NOT NULL,
    digest BLOB NOT NULL CHECK (length(digest) = 32),
    PRIMARY KEY (vault, source, revision),
    UNIQUE (vault, source, revision_key),
    FOREIGN KEY (vault, source) REFERENCES messages(vault, source),
    FOREIGN KEY (vault, source, parent) REFERENCES revisions(vault, source, revision)
) STRICT;

-- Only the current revision can own work. Corrections replace its lease.
CREATE TABLE jobs (
    vault TEXT NOT NULL,
    source TEXT NOT NULL,
    revision TEXT NOT NULL,
    lease BLOB,
    deadline INTEGER,
    attempts INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (vault, source),
    FOREIGN KEY (vault, source, revision)
        REFERENCES revisions(vault, source, revision) ON DELETE CASCADE
) STRICT;

PRAGMA application_id = 1146047794; -- DOM2
PRAGMA user_version = 1;
