-- One explicitly approved receipt. Capture writes only the target FK.
-- The fenced background transaction fills in the verified assertion,
-- predicate and exact witness bytes. Never copy the cited text here.
CREATE TABLE cited_relations (
    vault TEXT NOT NULL,
    source TEXT NOT NULL,
    revision TEXT NOT NULL,
    target INTEGER NOT NULL REFERENCES assertions(id) ON DELETE CASCADE,
    subject INTEGER UNIQUE REFERENCES assertions(id) ON DELETE CASCADE,
    kind TEXT CHECK(kind IN ('caused_by','after','before','refers_to')),
    proof_start INTEGER,
    proof_end INTEGER,
    PRIMARY KEY(vault,source,revision),
    FOREIGN KEY (vault,source,revision) REFERENCES revisions(vault,source,revision)
        ON DELETE CASCADE,
    CHECK ((subject IS NULL AND kind IS NULL AND proof_start IS NULL AND proof_end IS NULL)
        OR (subject IS NOT NULL AND kind IS NOT NULL AND proof_start IS NOT NULL
            AND proof_end IS NOT NULL AND proof_start>=0 AND proof_end>proof_start))
) STRICT;
CREATE INDEX cited_target ON cited_relations(target);
