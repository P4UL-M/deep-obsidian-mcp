//! Run with `cargo run -p deep-obsidian-memory --example synthetic_capture -- --synthetic`.
//! Exercises only generated, approved inputs. This binary never connects to
//! Codex, a model, a vault, a transcript or any persistent profile.

#[path = "synthetic_capture/client.rs"]
mod client;

use client::{Binding, Outcome, Spool};
use deep_obsidian_memory::{
    ledger::{Error, Evidence, Ledger, Speaker},
    Fact, Kind, Source, Status, Timeline, VaultId,
};
use rusqlite::Connection;
use std::{io::Cursor, path::Path, process::ExitCode};
use tempfile::TempDir;

fn tempdir() -> std::io::Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

const SUBMIT: &str = r#"{
   "hook_event_name":"UserPromptSubmit","session_id":"fixture","turn_id":"turn-7",
   "prompt":"Private preface\nRelease on Monday. Keep the migration procedure.\nPrivate appendix",
   "cwd":"ignored","transcript_path":"never-open","destination":"untrusted"
}"#;
const STOP: &str = r#"{
   "hook_event_name":"Stop","session_id":"fixture","turn_id":"turn-7",
   "stop_hook_active":false,"last_assistant_message":"Release on Sunday",
   "hidden":"ignored"
}"#;
const KEY: [u8; 16] = [7; 16];

fn fixture() -> Binding {
    Binding {
        actor: "lead",
        vault: VaultId("shared".into()),
        session: "fixture",
        turn: "turn-7",
        approved_prompt: "Release on Monday. Keep the migration procedure.",
        approved_answer: Some("Release on Sunday"),
    }
}

fn permit(vault: &VaultId, actor: &str) -> bool {
    vault.0 == "shared" && actor == "lead"
}

fn emit(dir: &Path, b: &Binding, hook: &str) -> Result<Outcome, Error> {
    // Reopen between deliveries like a short-lived client. Cursor is the
    // complete command input. The output stream must contain only hook JSON.
    let mut spool = Spool::new(Connection::open(dir.join("client.sqlite"))?)?;
    let mut reply = Vec::new();
    let result = spool.hook(Some(b), KEY, 12, Cursor::new(hook.as_bytes()), &mut reply);
    assert_eq!(reply, b"{}\n");
    result
}

/// An intentionally literal test double. Never infer a decision from assistant
/// text or count two replays of a source as separate confirmations.
fn extract(row: &Evidence) -> Result<Fact, Error> {
    let (by, status, quote) = match row.speaker {
        Speaker::User => (
            row.contributor.clone(),
            Status::Confirmed,
            "Release on Monday",
        ),
        Speaker::AssistantFinal => (
            "assistant".to_owned(),
            Status::Proposed,
            "Release on Sunday",
        ),
    };
    if !row.verifies(0..quote.len(), quote) {
        return Err(Error::Invalid);
    }
    Ok(Fact {
        id: row.source.revision.clone(),
        vault_id: row.vault.clone(),
        kind: Kind::Decision,
        value: quote.to_owned(),
        status,
        by,
        causal_link: None,
        alias_evidence: None,
        citation: None,
        contributor_ref: None,
        preference: None,
        sources: vec![row.source.clone()],
        project_id: None,
        conflict_group: None,
        time: Timeline {
            recorded_at: row.recorded_at,
            ..Default::default()
        },
    })
}

fn rebuild(db: &Ledger, b: &Binding, sources: &[Source]) -> Result<Vec<Fact>, Error> {
    let mut facts = Vec::new();
    for source in sources {
        let row = db.read(&b.vault, "member", source, |v, r| {
            v == &b.vault && r == "member"
        })?;
        facts.push(extract(&row)?);
    }
    Ok(facts)
}

// Fixed output from the literal extractor. Keep the provider disposable:
// every replay reconstructs the facts from separately authorized revisions.
struct Frozen(Vec<Fact>);

impl deep_obsidian_memory::Access for Frozen {
    fn readable(&self) -> Result<Vec<VaultId>, deep_obsidian_memory::Denied> {
        Ok(vec![fixture().vault])
    }
}

#[async_trait::async_trait]
impl deep_obsidian_memory::FactProvider for Frozen {
    async fn recall(
        &self,
        vault: &VaultId,
        _: &deep_obsidian_memory::Query,
        limit: usize,
    ) -> Result<deep_obsidian_memory::Page, deep_obsidian_memory::Unavailable> {
        assert_eq!(*vault, fixture().vault);
        assert!(self.0.len() <= limit);
        Ok(deep_obsidian_memory::Page {
            facts: self.0.clone(),
            partial: false,
        })
    }
}

async fn replay() -> Result<(), Error> {
    let client_dir = tempdir().map_err(|_| Error::Storage)?;
    let server_dir = tempdir().map_err(|_| Error::Storage)?;
    let binding = fixture();
    let b = &binding;
    let mut db = Ledger::open(server_dir.path())?;
    assert_eq!(emit(client_dir.path(), b, SUBMIT)?, Outcome::Pending);
    assert!(db.claim(&b.vault, b.actor, permit)?.is_none());
    assert_eq!(emit(client_dir.path(), b, SUBMIT)?, Outcome::Replay);
    assert_eq!(emit(client_dir.path(), b, STOP)?, Outcome::Sealed);
    assert_eq!(emit(client_dir.path(), b, STOP)?, Outcome::Replay);
    let open = || Spool::new(Connection::open(client_dir.path().join("client.sqlite"))?);
    let receipts = open()?.deliver(b, KEY, &mut db, permit)?;
    drop(db); // both commits survived, acknowledgement lost
    let mut db = Ledger::open(server_dir.path())?;
    let spool = open()?;
    assert_eq!(spool.deliver(b, KEY, &mut db, permit)?, receipts);
    spool.acknowledge(b, KEY)?;
    assert_eq!(emit(client_dir.path(), b, SUBMIT)?, Outcome::Replay);
    assert!(spool.deliver(b, KEY, &mut db, permit)?.is_empty());
    let mut facts = Vec::new();
    while let Some(lease) = db.claim(&b.vault, b.actor, permit)? {
        let fact = extract(lease.evidence())?;
        db.finish(&lease, permit)?;
        facts.push(fact);
    }
    assert_eq!(facts.len(), 2);
    assert_eq!(facts[0].status, Status::Confirmed);
    assert_eq!(facts[1].status, Status::Proposed);
    assert_eq!(rebuild(&db, b, &receipts)?, facts);

    // Quiescent, synthetic snapshot only. No live leases, network, provider,
    // paths from hook events or production archives are involved.
    let restore = tempdir().map_err(|_| Error::Storage)?;
    let snapshot = restore.path().join("memory.sqlite");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(&snapshot).map_err(|_| Error::Storage)?;
    let path = snapshot.to_str().ok_or(Error::Storage)?;
    let source = Connection::open(server_dir.path().join("memory.sqlite"))?;
    source.execute("VACUUM INTO ?", [path])?;
    let mut restored = Ledger::open(restore.path())?;
    let restored_facts = rebuild(&restored, b, &receipts)?;
    assert_eq!(restored_facts, facts);
    assert!(restored.claim(&b.vault, b.actor, permit)?.is_none());
    let fixture = Frozen(restored_facts);
    let query = deep_obsidian_memory::Query {
        query: "Release".into(),
        project_id: None,
        valid_at: 12,
        known_at: facts[1].time.recorded_at,
    };
    let answer = deep_obsidian_memory::recall(&fixture, &fixture, None, &query, None, 1024)
        .await
        .map_err(|_| Error::Invalid)?;
    let returned: Vec<_> = answer.facts.into_iter().map(|hit| hit.fact).collect();
    assert_eq!(returned, facts);
    restored.forget(&b.vault, "owner", &receipts[0], |v, actor| {
        *v == b.vault && actor == "owner"
    })?;
    assert_eq!(rebuild(&restored, b, &receipts), Err(Error::Unavailable));
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if std::env::args_os().skip(1).ne(["--synthetic"]) {
        eprintln!("Use --synthetic to run only the built-in release fixture.");
        return ExitCode::FAILURE;
    }
    if replay().await.is_err() {
        eprintln!("Synthetic replay failed");
        return ExitCode::FAILURE;
    }
    println!("Synthetic release replay passed: one decision, one proposal, two receipts, restart and local snapshot checked.");
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    const INTERRUPT: &str =
        r#"{"session_id":"fixture","turn_id":"turn-7","hook_event_name":"Interrupt"}"#;

    #[tokio::test]
    async fn release_survives_restart_and_lost_ack() {
        replay().await.unwrap();
    }

    #[test]
    fn interrupted_delivery_retries_only_the_missing_effect_in_the_bound_vault() {
        let client = tempdir().unwrap();
        let server = tempdir().unwrap();
        let mut db = Ledger::open(server.path()).unwrap();
        let b = fixture();
        emit(client.path(), &b, SUBMIT).unwrap();
        emit(client.path(), &b, STOP).unwrap();
        let spool =
            Spool::new(Connection::open(client.path().join("client.sqlite")).unwrap()).unwrap();
        let mut wrong = fixture();
        wrong.vault = VaultId("private".into());
        assert!(spool
            .deliver(&wrong, KEY, &mut db, |_, _| true)
            .unwrap()
            .is_empty());
        // Simulate a disconnect between user and assistant delivery.
        let checks = std::cell::Cell::new(0);
        assert_eq!(
            spool.deliver(&b, KEY, &mut db, |_, _| {
                checks.set(checks.get() + 1);
                checks.get() <= 2
            }),
            Err(Error::Unavailable)
        );
        let first = db.claim(&b.vault, b.actor, permit).unwrap().unwrap();
        db.finish(&first, permit).unwrap();
        let receipts = spool.deliver(&b, KEY, &mut db, permit).unwrap();
        assert_eq!(receipts[0], first.evidence().source);
        let second = db.claim(&b.vault, b.actor, permit).unwrap().unwrap();
        assert_eq!(receipts[1], second.evidence().source);
        db.finish(&second, permit).unwrap();
        assert!(db.claim(&b.vault, b.actor, permit).unwrap().is_none());
    }

    #[test]
    fn interrupted_or_incomplete_turn_never_reaches_a_worker() {
        let dir = tempdir().unwrap();
        let b = fixture();
        assert_eq!(emit(dir.path(), &b, STOP).unwrap(), Outcome::Gap);
        emit(dir.path(), &b, SUBMIT).unwrap();
        let spool =
            Spool::new(Connection::open(dir.path().join("client.sqlite")).unwrap()).unwrap();
        let mut db = Ledger::open(dir.path()).unwrap();
        assert!(spool.deliver(&b, KEY, &mut db, permit).unwrap().is_empty());
        assert_eq!(
            emit(dir.path(), &b, INTERRUPT).unwrap(),
            Outcome::Interrupted
        );
        assert_eq!(emit(dir.path(), &b, STOP).unwrap(), Outcome::Replay);
        assert!(spool.deliver(&b, KEY, &mut db, permit).unwrap().is_empty());
        assert!(db.claim(&b.vault, b.actor, permit).unwrap().is_none());
    }

    #[test]
    fn disabled_malformed_or_wrong_session_never_stages() {
        let mut spool = Spool::new(Connection::open_in_memory().unwrap()).unwrap();
        let b = fixture();
        let mut sink = Vec::new();
        assert_eq!(
            spool.hook(None, KEY, 12, Cursor::new(SUBMIT), &mut sink),
            Ok(Outcome::Disabled)
        );
        for invalid in [
            SUBMIT.replace("fixture", "another"),
            SUBMIT.replace("Monday", "Friday"),
            SUBMIT.replace("UserPromptSubmit", "PreToolUse"),
            SUBMIT[..8].to_owned(),
            "x".repeat(65537),
        ] {
            assert!(spool
                .hook(Some(&b), KEY, 12, Cursor::new(invalid), &mut sink)
                .is_err());
        }
        assert!(!spool
            .0
            .prepare("SELECT 1 FROM turns")
            .unwrap()
            .exists([])
            .unwrap());
    }

    #[test]
    fn absent_answer_and_revocation_preserve_only_approved_evidence() {
        let dir = tempdir().unwrap();
        let b = fixture();
        emit(dir.path(), &b, SUBMIT).unwrap();
        emit(
            dir.path(),
            &b,
            &STOP.replace("\"Release on Sunday\"", "null"),
        )
        .unwrap();
        let spool =
            Spool::new(Connection::open(dir.path().join("client.sqlite")).unwrap()).unwrap();
        let mut db = Ledger::open(dir.path()).unwrap();
        assert_eq!(
            spool.deliver(&b, KEY, &mut db, |_, _| false),
            Err(Error::Unavailable)
        );
        assert!(db.claim(&b.vault, b.actor, permit).unwrap().is_none());
        let refs = spool.deliver(&b, KEY, &mut db, permit).unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(
            db.read(&b.vault, b.actor, &refs[0], permit).unwrap().text,
            b.approved_prompt
        );
    }
}
