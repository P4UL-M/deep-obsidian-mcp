use super::*;
use std::cell::Cell;
use tempfile::tempdir;

fn segment<'a>(vault: &'a VaultId, text: &'a str) -> Segment<'a> {
    Segment {
        destination: vault,
        message_key: [1; 16],
        revision_key: [2; 16],
        parent: None,
        speaker: Speaker::User,
        observed_at: 7,
        excerpt: Approved::select(text, 0..text.len(), &[]).unwrap(),
    }
}

fn allow(_: &VaultId, _: &str) -> bool {
    true
}

fn revoked_before_commit() -> impl Fn(&VaultId, &str) -> bool {
    let current = Cell::new(true);
    move |_, _| current.replace(false)
}

#[test]
fn destination_receives_only_the_approved_utf8_slice() {
    let dir = tempdir().unwrap();
    let mut db = Ledger::open(dir.path()).unwrap();
    let shared = VaultId("shared".into());
    let private = VaultId("private".into());
    let text = "unrelated | déploiement lundi | hidden";
    let range = "unrelated | ".len()..text.find(" | hidden").unwrap();
    let exclusions = [0..range.start, range.end..text.len()];
    let mut part = segment(&shared, text);
    part.excerpt = Approved::select(text, range, &exclusions).unwrap();
    let source = db
        .accept("alice", part, |v, actor| v == &shared && actor == "alice")
        .unwrap();
    let record = db
        .read(&shared, "bob", &source, |v, reader| {
            v == &shared && reader == "bob"
        })
        .unwrap();
    assert_eq!(record.contributor, "alice");
    assert!(matches!(record.speaker, Speaker::User));
    assert_eq!(record.text, "déploiement lundi");
    assert!(record.verifies(0..3, "dé"));
    assert!(!record.verifies(0..2, "dé"));
    assert!(!record.verifies(0..3, "de"));
    assert!(!record.verifies(0..0, ""));
    assert!(db.read(&private, "alice", &source, allow).is_err());
    assert!(db
        .read(&shared, "bob", &source, revoked_before_commit())
        .is_err());
    assert!(db.claim(&private, "alice", allow).unwrap().is_none());
    assert!(db.claim(&shared, "bob", allow).unwrap().is_none());
    assert!(db.claim(&shared, "alice", |_, _| false).is_err());
    assert!(db.claim(&shared, "alice", allow).unwrap().is_some());

    // Inspect only this generated fixture, including its live SQLite WAL.
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        for rejected in [b"hidden".as_slice(), b"unrelated"] {
            assert!(!bytes
                .windows(rejected.len())
                .any(|window| window == rejected));
        }
    }
}

#[test]
fn mixed_sensitive_or_invalid_selections_fail_closed() {
    for span in [0..0, 0..1, 0..3, 0..30] {
        assert!(Approved::select("é!", span, std::slice::from_ref(&(2..3))).is_err());
    }
    assert!(Approved::select("é!", 0..2, std::slice::from_ref(&(1..3))).is_err());
    assert!(Approved::select("é!", 0..2, std::slice::from_ref(&(2..3))).is_ok());
    assert!(Approved::select(" ", 0..1, &[]).is_err());
    assert!(Approved::select(&"a".repeat(8193), 0..8193, &[]).is_err());
}

#[test]
fn correction_is_an_immutable_child_and_invalidates_old_work() {
    let dir = tempdir().unwrap();
    let mut db = Ledger::open(dir.path()).unwrap();
    let vault = VaultId("shared".into());
    let original = db
        .accept("alice", segment(&vault, "Friday"), allow)
        .unwrap();
    let stale = db.claim(&vault, "alice", allow).unwrap().unwrap();
    assert_eq!(
        db.accept("alice", segment(&vault, "Monday"), allow),
        Err(Error::Conflict)
    );
    let mut correction = segment(&vault, "Monday");
    correction.parent = Some(&original);
    correction.revision_key = [3; 16];
    let updated = db.accept("alice", correction, allow).unwrap();
    assert_eq!(original.source_id, updated.source_id);
    assert_ne!(original.revision, updated.revision);
    let changed = db.read(&vault, "bob", &updated, allow).unwrap();
    assert_eq!(changed.parent, Some(original.clone()));
    assert_eq!(changed.vault, vault);
    assert_eq!(db.finish(&stale, allow), Err(Error::Stale));
    assert_eq!(
        db.read(&vault, "bob", &original, allow).unwrap().text,
        "Friday"
    );
    assert_eq!(
        db.read(&vault, "bob", &updated, allow).unwrap().text,
        "Monday"
    );
    let mut fork = segment(&vault, "Sunday");
    fork.parent = Some(&original);
    fork.revision_key = [4; 16];
    assert_eq!(db.accept("alice", fork, allow), Err(Error::Conflict));
    assert_eq!(
        db.accept("alice", segment(&vault, "Friday"), allow)
            .unwrap(),
        original
    );
    let next = db.claim(&vault, "alice", allow).unwrap().unwrap();
    assert_eq!(next.evidence().source, updated);
    db.finish(&next, allow).unwrap();
    assert!(db.claim(&vault, "alice", allow).unwrap().is_none());
}

#[test]
fn saturated_queue_accepts_replays_and_corrections_without_displacing_work() {
    let dir = tempdir().unwrap();
    let mut db = Ledger::open(dir.path()).unwrap();
    let vault = VaultId("shared".into());
    let other = VaultId("private".into());
    let first = db
        .accept("alice", segment(&vault, "Monday"), allow)
        .unwrap();
    for i in 1..MAX_PENDING_PER_VAULT {
        let mut next = segment(&vault, "Friday");
        next.message_key = (i as u128).to_be_bytes();
        db.accept("alice", next, allow).unwrap();
    }
    let overflow = || segment(&vault, "Tuesday");
    assert_eq!(
        db.accept("bob", overflow(), allow),
        Err(Error::Backpressure)
    );
    db.accept("bob", segment(&other, "Tuesday"), allow).unwrap();
    assert_eq!(
        db.accept("alice", segment(&vault, "Monday"), allow)
            .unwrap(),
        first
    );
    let mut change = segment(&vault, "Thursday");
    change.revision_key = [9; 16];
    change.parent = Some(&first);
    let updated = db.accept("alice", change, allow).unwrap();
    let job = db.claim(&vault, "alice", allow).unwrap().unwrap();
    assert_eq!(job.evidence().source, updated);
    db.finish(&job, allow).unwrap();
    db.accept("bob", overflow(), allow).unwrap();
}

#[test]
fn independent_audience_and_attribution_are_part_of_the_delivery_identity() {
    let dir = tempdir().unwrap();
    let mut db = Ledger::open(dir.path()).unwrap();
    let shared = VaultId("shared".into());
    let private = VaultId("private".into());
    let first = db
        .accept("alice", segment(&shared, "Monday"), allow)
        .unwrap();
    let second = db
        .accept("alice", segment(&private, "Monday"), allow)
        .unwrap();
    let third = db.accept("bob", segment(&shared, "Monday"), allow).unwrap();
    assert_ne!(first.source_id, second.source_id);
    assert_ne!(first.source_id, third.source_id);
    assert!(db.read(&shared, "bob", &second, allow).is_err());
    let mut proposal = segment(&shared, "Monday");
    proposal.speaker = Speaker::AssistantFinal;
    assert_eq!(db.accept("alice", proposal, allow), Err(Error::Conflict));
    let mut assistant = segment(&shared, "Sunday");
    assistant.speaker = Speaker::AssistantFinal;
    assistant.message_key = [9; 16];
    let suggestion = db.accept("alice", assistant, allow).unwrap();
    let mut impersonation = segment(&shared, "Monday");
    impersonation.message_key = [9; 16];
    impersonation.revision_key = [5; 16];
    impersonation.parent = Some(&suggestion);
    assert_eq!(
        db.accept("alice", impersonation, allow),
        Err(Error::Conflict)
    );
    let source = db.read(&shared, "bob", &suggestion, allow).unwrap();
    assert!(matches!(source.speaker, Speaker::AssistantFinal));
}

#[test]
fn failure_to_enqueue_or_late_revocation_rolls_back_both_rows() {
    let dir = tempdir().unwrap();
    let mut db = Ledger::open(dir.path()).unwrap();
    let vault = VaultId("shared".into());
    db.0.execute_batch(
        "CREATE TEMP TRIGGER fail_job BEFORE INSERT ON jobs
         BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
    )
    .unwrap();
    assert_eq!(
        db.accept("alice", segment(&vault, "Monday"), allow),
        Err(Error::Storage)
    );
    db.0.execute_batch("DROP TRIGGER fail_job").unwrap();
    assert_eq!(
        db.accept("alice", segment(&vault, "Monday"), revoked_before_commit()),
        Err(Error::Unavailable)
    );
    for table in ["messages", "revisions", "jobs"] {
        let count: i64 =
            db.0.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
        assert_eq!(count, 0);
    }
    db.accept("alice", segment(&vault, "Monday"), allow)
        .unwrap();
    assert!(db.claim(&vault, "alice", revoked_before_commit()).is_err());
    let lease = db.claim(&vault, "alice", allow).unwrap().unwrap();
    assert_eq!(
        db.finish(&lease, revoked_before_commit()),
        Err(Error::Unavailable)
    );
    db.finish(&lease, allow).unwrap();
    assert_eq!(db.finish(&lease, allow), Err(Error::Stale));
}

#[test]
fn lost_ack_restart_and_expired_worker_produce_one_completion() {
    let dir = tempdir().unwrap();
    let vault = VaultId("shared".into());
    let first = Ledger::open(dir.path())
        .unwrap()
        .accept("alice", segment(&vault, "Monday"), allow)
        .unwrap();
    let mut db = Ledger::open(dir.path()).unwrap();
    let replay = db
        .accept("alice", segment(&vault, "Monday"), allow)
        .unwrap();
    assert_eq!(first, replay);
    let abandoned = db.claim(&vault, "alice", allow).unwrap().unwrap();
    let mut second = Ledger::open(dir.path()).unwrap();
    assert!(second.claim(&vault, "alice", allow).unwrap().is_none());
    second
        .0
        .execute("UPDATE jobs SET deadline=unixepoch()-1", [])
        .unwrap();
    assert_eq!(db.finish(&abandoned, allow), Err(Error::Stale));
    let fresh = second.claim(&vault, "alice", allow).unwrap().unwrap();
    assert_eq!(fresh.evidence().source, first);
    assert_eq!(db.finish(&abandoned, allow), Err(Error::Stale));
    second.finish(&fresh, allow).unwrap();
    assert_eq!(
        db.accept("alice", segment(&vault, "Monday"), allow)
            .unwrap(),
        first
    );
    assert!(db.claim(&vault, "alice", allow).unwrap().is_none());
}

#[test]
fn erasure_survives_reopen_and_blocks_old_and_new_revisions() {
    let dir = tempdir().unwrap();
    let vault = VaultId("shared".into());
    let mut db = Ledger::open(dir.path()).unwrap();
    let original = db
        .accept("alice", segment(&vault, "Friday"), allow)
        .unwrap();
    let mut correction = segment(&vault, "Monday");
    correction.parent = Some(&original);
    correction.revision_key = [3; 16];
    let updated = db.accept("alice", correction, allow).unwrap();
    let active = db.claim(&vault, "alice", allow).unwrap().unwrap();
    assert_eq!(
        db.forget(&vault, "owner", &original, revoked_before_commit()),
        Err(Error::Unavailable)
    );
    db.forget(&vault, "owner", &original, allow).unwrap();
    drop(db);
    let mut db = Ledger::open(dir.path()).unwrap();
    db.forget(&vault, "owner", &original, allow).unwrap();
    assert_eq!(db.finish(&active, allow), Err(Error::Stale));
    assert!(db.read(&vault, "bob", &original, allow).is_err());
    assert!(db.read(&vault, "bob", &updated, allow).is_err());
    assert_eq!(
        db.accept("alice", segment(&vault, "Friday"), allow),
        Err(Error::Unavailable)
    );
    let mut rewrite = segment(&vault, "Tuesday");
    rewrite.parent = Some(&updated);
    rewrite.revision_key = [4; 16];
    assert_eq!(db.accept("alice", rewrite, allow), Err(Error::Unavailable));
    assert!(db.claim(&vault, "alice", allow).unwrap().is_none());
}

#[test]
fn unrelated_or_newer_databases_and_corrupted_evidence_are_rejected() {
    let dir = tempdir().unwrap();
    let mut db = Ledger::open(dir.path()).unwrap();
    let vault = VaultId("shared".into());
    let original = db
        .accept("alice", segment(&vault, "Friday"), allow)
        .unwrap();
    db.0.execute("UPDATE revisions SET excerpt='Monday'", [])
        .unwrap();
    assert!(matches!(
        db.read(&vault, "bob", &original, allow),
        Err(Error::Storage)
    ));
    assert!(matches!(
        db.claim(&vault, "alice", allow),
        Err(Error::Storage)
    ));
    db.0.execute_batch("PRAGMA user_version=6").unwrap();
    drop(db);
    assert!(matches!(Ledger::open(dir.path()), Err(Error::Storage)));
    let other = tempdir().unwrap();
    let foreign = Connection::open(other.path().join("memory.sqlite")).unwrap();
    foreign
        .execute_batch("CREATE TABLE unrelated(id INTEGER PRIMARY KEY)")
        .unwrap();
    drop(foreign);
    assert!(matches!(Ledger::open(other.path()), Err(Error::Storage)));
}

#[test]
fn legacy_journal_gets_an_empty_subject_index_without_guessing_from_mentions() {
    let dir = tempdir().unwrap();
    let mut db = Ledger::open(dir.path()).unwrap();
    let vault = VaultId("fixture".into());
    let source = db
        .accept(
            "alice",
            segment(&vault, "Project Atlas starts Monday."),
            allow,
        )
        .unwrap();
    db.0.execute_batch(
        "DROP TABLE preference_episodes;
         DROP TABLE preference_observations;
         DROP TRIGGER bind_contributor;
         DROP TABLE contributor_handles;
         DROP TABLE causal_edges;
         DROP TABLE entity_subjects;
         PRAGMA user_version=2",
    )
    .unwrap();
    drop(db);
    let db = Ledger::open(dir.path()).unwrap();
    assert_eq!(
        db.read(&vault, "alice", &source, allow).unwrap().text,
        "Project Atlas starts Monday."
    );
    assert!(!db
        .0
        .prepare("SELECT 1 FROM entity_subjects")
        .unwrap()
        .exists([])
        .unwrap());
}
