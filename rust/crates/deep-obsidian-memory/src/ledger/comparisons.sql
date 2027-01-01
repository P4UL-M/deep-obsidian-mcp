-- A public actor handle is generated independently per authorized vault.
-- Never emit the control-plane login or accept client-provided attribution.
CREATE TABLE contributor_handles (
    vault TEXT NOT NULL,
    actor TEXT NOT NULL,
    handle TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    PRIMARY KEY(vault,actor)
) STRICT;
INSERT INTO contributor_handles(vault,actor) SELECT DISTINCT vault,actor FROM messages WHERE head IS NOT NULL;
CREATE TRIGGER bind_contributor AFTER INSERT ON messages BEGIN
    INSERT OR IGNORE INTO contributor_handles(vault,actor) VALUES(new.vault,new.actor);
END;

-- The existing projection worker assigns each grounded comparison to a
-- speaker-local choice set. Revision visibility and support change together.
CREATE TABLE preference_observations (
    id TEXT NOT NULL PRIMARY KEY DEFAULT (lower(hex(randomblob(16)))),
    slot BLOB NOT NULL UNIQUE CHECK(length(slot)=32),
    context TEXT NOT NULL,
    first_choice TEXT NOT NULL,
    second_choice TEXT NOT NULL CHECK(first_choice < second_choice)
) STRICT;
CREATE TABLE preference_episodes (
    assertion INTEGER PRIMARY KEY REFERENCES assertions(id) ON DELETE CASCADE,
    observation TEXT NOT NULL REFERENCES preference_observations(id),
    picks_first INTEGER NOT NULL CHECK(picks_first IN (0,1))
) STRICT;
CREATE INDEX episode_scope ON preference_episodes(observation);
CREATE TRIGGER forget_observation AFTER DELETE ON preference_episodes BEGIN
    DELETE FROM preference_observations WHERE id=old.observation
       AND NOT EXISTS(SELECT 1 FROM preference_episodes WHERE observation=old.observation);
END;
PRAGMA user_version=5;
