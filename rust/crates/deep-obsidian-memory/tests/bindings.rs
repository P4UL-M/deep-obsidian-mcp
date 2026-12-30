//! Private, synthetic server traces. Nothing here opens a real note.
use async_trait::async_trait;
use deep_obsidian_memory::bindings::*;
use deep_obsidian_memory::*;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

const BODY: &[u8] = b"Run migrate --check";
const HANDLE: &str = "nr45";

struct Server {
    fact: Fact,
    call: Call,
    target: Section,
    outcome: Option<Outcome>,
    current: Option<Section>,
    revoked: AtomicBool,
    reads: AtomicUsize,
    response: Read,
    revoke_on_open: bool,
}

impl Server {
    fn new() -> Self {
        let turn = Source {
            source_id: "approved".into(),
            revision: "t2".into(),
        };
        let fact = Fact {
            id: "release".into(),
            vault_id: VaultId("shared".into()),
            kind: Kind::Decision,
            value: "Release on Monday".into(),
            status: Status::Confirmed,
            by: "lead".into(),
            sources: vec![turn.clone()],
            project_id: None,
            conflict_group: None,
            time: Timeline::default(),
        };
        let call = Call {
            operation: "op-private".into(),
            actor: "actor-private".into(),
            client: "client-private".into(),
            session: "session-private".into(),
            branch: "branch-private".into(),
            turn,
            call_id: "tool-private".into(),
        };
        let target = Section {
            note: Identity {
                vault_id: fact.vault_id.clone(),
                mount_generation: 2,
                incarnation: "note1".into(),
            },
            anchor: "Migration".into(),
            path: "Release.md".into(),
            revision: "n1".into(),
            digest: Sha256::digest(BODY).into(),
        };
        Self {
            fact,
            call,
            outcome: Some(Outcome::Authored),
            current: Some(target.clone()),
            revoked: AtomicBool::new(false),
            reads: AtomicUsize::new(0),
            response: Read {
                section: target.clone(),
                bytes: BODY.into(),
            },
            revoke_on_open: false,
            target,
        }
    }

    fn bind(&self) -> Option<Bindings> {
        let mut bindings = Bindings::default();
        let selection = Selection::new(
            &self.fact,
            self.call.clone(),
            self.target.clone(),
            Outcome::Authored,
        );
        bindings.bind(self, &self.fact, &selection)?;
        Some(bindings)
    }
}

impl Receipts for Server {
    fn authenticated(&self, _: &VaultId, _: &str) -> Option<Receipt> {
        // Intentionally return the same receipt for every lookup. The contract
        // must independently verify its correlation and scope.
        Some(Receipt {
            call: self.call.clone(),
            section: self.target.clone(),
            handle: HANDLE.into(),
            outcome: self.outcome?,
        })
    }
}

impl Metadata for Server {
    fn current(&self, operation: &str, _: &Identity, _: &str) -> Option<Section> {
        assert_eq!(operation, self.call.operation);
        if self.revoked.load(SeqCst) {
            return None;
        }
        self.current.clone()
    }
}

impl Access for Server {
    fn readable(&self) -> Result<Vec<VaultId>, Denied> {
        Ok(vec![self.fact.vault_id.clone()])
    }
}

#[async_trait]
impl FactProvider for Server {
    async fn recall(&self, vault: &VaultId, _: &Query, _: usize) -> Result<Page, Unavailable> {
        assert_eq!(*vault, self.fact.vault_id);
        Ok(Page {
            facts: vec![self.fact.clone()],
            partial: false,
        })
    }
}

#[async_trait]
impl Reader for Server {
    async fn read_section(&self, operation: &str, target: &Section) -> Option<Read> {
        assert_eq!(operation, self.call.operation);
        assert!(Some(target) == self.current.as_ref());
        self.reads.fetch_add(1, SeqCst);
        if self.revoke_on_open {
            self.revoked.store(true, SeqCst);
        }
        Some(self.response.clone())
    }
}

#[test]
fn only_the_authenticated_call_and_exact_evidence_can_bind() {
    let mut server = Server::new();
    let mut bindings = Bindings::default();
    let select = |call, section| Selection::new(&server.fact, call, section, Outcome::Authored);
    let valid = select(server.call.clone(), server.target.clone());
    let mut other_call = server.call.clone();
    other_call.call_id = "concurrent".into();
    let mut other_turn = server.call.clone();
    other_turn.turn.revision = "t3".into();
    let mut other_edit = server.target.clone();
    other_edit.anchor = "Other successful edit".into();
    for invalid in [
        select(other_call, server.target.clone()),
        select(other_turn, server.target.clone()),
        select(server.call.clone(), other_edit),
    ] {
        assert!(bindings.bind(&server, &server.fact, &invalid).is_none());
    }
    let mut corrected = server.fact.clone();
    corrected.value = "Release on Tuesday".into();
    assert!(bindings.bind(&server, &corrected, &valid).is_none());
    server.outcome = None;
    assert!(bindings.bind(&server, &server.fact, &valid).is_none());
    server.outcome = Some(Outcome::Consulted);
    assert!(bindings.bind(&server, &server.fact, &valid).is_none());
    let observed = Selection::new(
        &server.fact,
        server.call.clone(),
        server.target.clone(),
        Outcome::Consulted,
    );
    bindings.bind(&server, &server.fact, &observed).unwrap();
    assert!(bindings.view(&server).pointer(&corrected).is_none());
    assert!(bindings.view(&server).pointer(&server.fact).is_some());
    server.outcome = Some(Outcome::Authored);
    server.target.note.vault_id = VaultId("private".into());
    assert!(server.bind().is_none());
}

#[tokio::test]
async fn unavailable_note_removes_only_the_optional_context() {
    let server = Server::new();
    let rows = server.bind().unwrap();
    let view = rows.view(&server);
    let query = Query {
        query: "Release".into(),
        project_id: None,
        valid_at: 4,
        known_at: 4,
    };
    let linked = recall(&server, &server, Some(&view), &query, None, 1024)
        .await
        .unwrap();
    assert_eq!(linked.facts[0].note_refs[0].handle, HANDLE);
    server.revoked.store(true, SeqCst);
    let plain = recall(&server, &server, Some(&view), &query, None, 1024)
        .await
        .unwrap();
    assert_eq!(plain.facts.len(), 1);
    assert!(plain.facts[0].note_refs.is_empty());
    assert_eq!(linked.facts[0].fact, plain.facts[0].fact);
    assert_eq!(server.reads.load(SeqCst), 0);
}

#[tokio::test]
async fn metadata_only_then_explicit_read_with_live_grants() {
    let mut server = Server::new();
    let rows = server.bind().unwrap();
    let pointer = rows.view(&server).pointer(&server.fact).unwrap();
    let json = serde_json::to_string(&pointer).unwrap();
    assert!(!json.contains("private") && !json.contains("migrate --check"));
    assert_eq!(pointer.revision, "n1");
    assert_eq!(server.reads.load(SeqCst), 0);
    assert_eq!(rows.follow(&server, &pointer.handle).await.unwrap(), BODY);

    server.revoked.store(true, SeqCst);
    assert!(rows.view(&server).pointer(&server.fact).is_none());
    assert!(rows.follow(&server, HANDLE).await.is_none());
    server.revoked.store(false, SeqCst);
    server.current = None; // feed down, tombstone or ambiguous identity
    assert!(rows.view(&server).pointer(&server.fact).is_none());
    assert!(rows.follow(&server, HANDLE).await.is_none());
    assert!(rows.follow(&server, "invented").await.is_none());
    assert_eq!(server.reads.load(SeqCst), 1);
}

#[tokio::test]
async fn changes_during_open_withhold_every_byte() {
    let mut server = Server::new();
    let rows = server.bind().unwrap();
    server.response.bytes = b"Run migrate --force".into();
    assert!(rows.follow(&server, HANDLE).await.is_none());
    server.response.bytes = BODY.into();
    server.response.section.revision = "n2".into();
    assert!(rows.follow(&server, HANDLE).await.is_none());
    server.response.section = server.target.clone();
    server.response.section.note.incarnation = "replacement".into();
    assert!(rows.follow(&server, HANDLE).await.is_none());
    server.response.section = server.target.clone();
    server.revoke_on_open = true;
    assert!(rows.follow(&server, HANDLE).await.is_none());
    assert_eq!(server.reads.load(SeqCst), 4);
}

#[tokio::test]
async fn verified_move_survives_then_unrelated_edit_rotates_the_reference() {
    let mut server = Server::new();
    let mut rows = server.bind().unwrap();
    let mut moved = server.target.clone();
    moved.path = "Moved.md".into();
    server.current = Some(moved.clone());
    assert!(rows.view(&server).pointer(&server.fact).is_none());
    rows.reconcile(HANDLE, &server.target, Change::Rename(moved.clone()));
    let updated = rows.view(&server).pointer(&server.fact).unwrap();
    assert_eq!(updated.path, "Moved.md");
    server.response.section = moved.clone();
    assert_eq!(rows.follow(&server, HANDLE).await.unwrap(), BODY);

    let mut edited = moved.clone();
    edited.revision = "n2".into();
    server.current = Some(edited.clone());
    server.response.section = edited.clone();
    rows.reconcile(
        HANDLE,
        &moved,
        Change::Revalidated {
            section: edited,
            fresh: "nr46".into(),
        },
    );
    assert!(rows.follow(&server, HANDLE).await.is_none());
    let new = rows.view(&server).pointer(&server.fact).unwrap();
    assert_eq!(new.revision, "n2");
    assert_eq!(rows.follow(&server, &new.handle).await.unwrap(), BODY);
}

#[tokio::test]
async fn replacement_remap_deletion_and_section_drift_are_terminal() {
    let server = Server::new();
    let mut edited = server.target.clone();
    edited.revision = "n2".into();
    let mut remapped = edited.clone();
    remapped.note.mount_generation += 1;
    let mut recreated = edited.clone();
    recreated.note.incarnation = "note2".into();
    edited.digest = Sha256::digest(b"changed").into();
    let mut changes = vec![Change::Retire];
    for section in [edited, remapped, recreated] {
        changes.push(Change::Revalidated {
            section,
            fresh: "other".into(),
        });
    }
    for change in changes {
        let mut rows = server.bind().unwrap();
        rows.reconcile(HANDLE, &server.target, change);
        let old = Selection::new(
            &server.fact,
            server.call.clone(),
            server.target.clone(),
            Outcome::Authored,
        );
        assert!(rows.bind(&server, &server.fact, &old).is_none());
        // Returning the original metadata and bytes cannot resurrect a binding.
        assert!(rows.view(&server).pointer(&server.fact).is_none());
        assert!(rows.follow(&server, HANDLE).await.is_none());
    }
    assert_eq!(server.reads.load(SeqCst), 0);
}
