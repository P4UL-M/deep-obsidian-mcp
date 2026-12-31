-- V2. Projection only. Each entry points at the exact approved UTF-8 bytes.
ALTER TABLE messages ADD COLUMN project_id TEXT;
-- Optional trusted validity, independent of receipt time and model output.
ALTER TABLE revisions ADD COLUMN valid_from INTEGER;
ALTER TABLE revisions ADD COLUMN valid_until INTEGER;
CREATE TABLE assertions (
    id INTEGER PRIMARY KEY,
    vault TEXT NOT NULL,
    source TEXT NOT NULL,
    revision TEXT NOT NULL,
    start_byte INTEGER NOT NULL CHECK(start_byte >= 0),
    end_byte INTEGER NOT NULL CHECK(end_byte > start_byte),
    kind TEXT NOT NULL,
    vector BLOB,
    encoder TEXT,
    status TEXT NOT NULL,
    conflict_group TEXT,
    UNIQUE (vault, source, revision, start_byte, end_byte),
    FOREIGN KEY (vault,source,revision) REFERENCES revisions(vault,source,revision)
        ON DELETE CASCADE
) STRICT;
-- Incrementally maintain evidence for exact preference consensus. The
-- normalized key is a digest, never an identity shared across profiles.
CREATE TABLE preferences (
    assertion INTEGER PRIMARY KEY REFERENCES assertions(id) ON DELETE CASCADE,
    signature BLOB NOT NULL CHECK(length(signature)=32)
) STRICT;
CREATE INDEX correction_at ON revisions(vault, source, parent);
-- Never store a second retrievable copy of the excerpt. Full-text hits
-- are candidates only. Return values are sliced from verified evidence.
CREATE VIRTUAL TABLE assertion_terms USING fts5(
    terms, content='', contentless_delete=1,
    tokenize='unicode61 remove_diacritics 2'
);
INSERT INTO assertion_terms(assertion_terms,rank) VALUES('secure-delete',1);
CREATE TRIGGER erase_terms AFTER DELETE ON assertions BEGIN
    DELETE FROM assertion_terms WHERE rowid=old.id;
END;

CREATE TABLE mentions (
    assertion INTEGER NOT NULL REFERENCES assertions(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    label TEXT NOT NULL,
    PRIMARY KEY(assertion,name)
) STRICT;
CREATE INDEX resolve_entity ON mentions(name, assertion);
CREATE TABLE committed (
    vault TEXT NOT NULL,
    source TEXT NOT NULL,
    revision TEXT NOT NULL,
    model TEXT NOT NULL,
    indexed_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (vault,source,revision),
    FOREIGN KEY (vault,source,revision) REFERENCES revisions(vault,source,revision) ON DELETE CASCADE
) STRICT;
ALTER TABLE jobs ADD COLUMN failure TEXT;
PRAGMA user_version=2;
