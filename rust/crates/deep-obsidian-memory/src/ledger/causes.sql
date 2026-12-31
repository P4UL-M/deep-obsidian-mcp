-- One declaration per proof. All three are assertions in the same revision.
CREATE TABLE causal_edges (
    proof INTEGER PRIMARY KEY REFERENCES assertions(id) ON DELETE CASCADE,
    cause INTEGER NOT NULL REFERENCES assertions(id) ON DELETE CASCADE,
    effect INTEGER NOT NULL REFERENCES assertions(id) ON DELETE CASCADE,
    CHECK (cause <> effect AND cause <> proof AND effect <> proof)
) STRICT;
PRAGMA user_version=4;
