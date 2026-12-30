//! Synthetic release fixture. Discovery returns only matching locators.
//! The private side of the fixture is never mounted or queried.
use async_trait::async_trait;
use deep_obsidian_memory::bindings::*;
use deep_obsidian_memory::*;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

pub const COMMAND: &[u8] = b"Run migrate --check";
pub const UPDATED: &[u8] = b"Run migrate --validate";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Case {
    Verified,
    Correction,
    Unverified,
    Stale,
    ChangedAfterRecall,
    Absent,
    Ambiguous,
    Denied,
    CorruptRead,
    RevokedBeforeOpen,
    RevokedDuringOpen,
    FactOnly,
    Execution,
}

pub struct Fixture {
    pub fact: Fact,
    pub call: Call,
    pub original: Section,
    pub notes: Vec<Read>,
    pub opened: AtomicUsize,
    pub revoked: AtomicBool,
    pub case: Case,
}

impl Fixture {
    pub fn new(case: Case) -> Self {
        let turn = Source {
            source_id: "t2".into(),
            revision: "r1".into(),
        };
        let fact = Fact {
            id: "d2".into(),
            vault_id: VaultId("team".into()),
            kind: Kind::Decision,
            value: "Monday".into(),
            status: Status::Confirmed,
            by: "lead".into(),
            sources: vec![turn.clone()],
            project_id: None,
            conflict_group: None,
            time: Timeline {
                recorded_at: 20,
                ..Default::default()
            },
        };
        let call = Call {
            operation: "op8".into(),
            actor: "editor".into(),
            client: "test".into(),
            session: "s1".into(),
            branch: "main".into(),
            turn,
            call_id: "call8".into(),
        };
        let original = Section {
            note: Identity {
                vault_id: fact.vault_id.clone(),
                mount_generation: 1,
                incarnation: "note1".into(),
            },
            anchor: "Migration".into(),
            path: "Release.md".into(),
            revision: "n1".into(),
            digest: Sha256::digest(COMMAND).into(),
        };
        let note = Read {
            section: original.clone(),
            bytes: COMMAND.into(),
        };
        let mut notes = vec![note.clone()];
        let mut distractor = note.clone();
        distractor.section.anchor = "Rollback".into();
        distractor.bytes = b"Run rollback".into();
        distractor.section.digest = Sha256::digest(&distractor.bytes).into();
        notes.push(distractor);
        let mut fixture = Self {
            fact,
            call,
            original,
            notes,
            opened: AtomicUsize::new(0),
            revoked: AtomicBool::new(case == Case::Denied),
            case,
        };
        match case {
            Case::Absent => fixture.notes.clear(),
            Case::Ambiguous => fixture.notes.push(note),
            Case::Stale => fixture.edit(),
            _ => {}
        }
        fixture
    }

    fn edit(&mut self) {
        for note in &mut self.notes {
            note.section.revision = "n2".into();
            if note.section.anchor == "Migration" {
                note.bytes = UPDATED.into();
                note.section.digest = Sha256::digest(UPDATED).into();
            }
        }
    }

    pub fn after_recall(&mut self) {
        match self.case {
            Case::RevokedBeforeOpen => self.revoked.store(true, SeqCst),
            Case::ChangedAfterRecall => self.edit(),
            _ => {}
        }
    }

    pub fn bindings(&self) -> Bindings {
        let mut links = Bindings::default();
        let selection = Selection::new(
            &self.fact,
            self.call.clone(),
            self.original.clone(),
            Outcome::Authored,
        );
        let bound = links.bind(self, &self.fact, &selection);
        assert_eq!(bound.is_some(), self.case != Case::Unverified);
        links
    }

    pub fn search(&self, query: &str) -> Vec<Section> {
        if self.revoked.load(SeqCst) {
            return vec![];
        }
        let terms = query.to_lowercase().replace("mise à niveau", "migration");
        self.notes
            .iter()
            .filter(|n| terms.contains(&n.section.anchor.to_lowercase()))
            .map(|n| n.section.clone())
            .collect()
    }
}

impl Access for Fixture {
    fn readable(&self) -> Result<Vec<VaultId>, Denied> {
        // Note-specific revocation leaves the independent decision readable.
        Ok(vec![self.fact.vault_id.clone()])
    }
}

#[async_trait]
impl FactProvider for Fixture {
    async fn recall(&self, vault: &VaultId, _: &Query, _: usize) -> Result<Page, Unavailable> {
        assert_eq!(*vault, self.fact.vault_id);
        let mut facts = vec![self.fact.clone()];
        if self.case == Case::Correction {
            let mut previous = self.fact.clone();
            previous.id = "d1".into();
            previous.value = "Friday".into();
            previous.sources[0].source_id = "t1".into();
            previous.time.recorded_at = 10;
            previous.time.recorded_until = Some(20);
            facts.insert(0, previous);
        }
        Ok(Page {
            facts,
            partial: false,
        })
    }
}

impl Receipts for Fixture {
    fn authenticated(&self, vault: &VaultId, operation: &str) -> Option<Receipt> {
        if self.case == Case::Unverified
            || vault != &self.fact.vault_id
            || operation != self.call.operation
        {
            return None;
        }
        Some(Receipt {
            call: self.call.clone(),
            section: self.original.clone(),
            handle: "nr7".into(),
            outcome: Outcome::Authored,
        })
    }
}

impl Metadata for Fixture {
    fn current(&self, operation: &str, note: &Identity, anchor: &str) -> Option<Section> {
        if self.revoked.load(SeqCst) || operation != self.call.operation {
            return None;
        }
        let mut matches = self
            .notes
            .iter()
            .filter(|n| n.section.note == *note && n.section.anchor == anchor);
        let first = matches.next()?;
        matches.next().is_none().then(|| first.section.clone())
    }
}

#[async_trait]
impl Reader for Fixture {
    async fn read_section(&self, operation: &str, target: &Section) -> Option<Read> {
        if self.current(operation, &target.note, &target.anchor)? != *target {
            return None;
        }
        let actual = self.notes.iter().find(|n| n.section == *target)?;
        self.opened.fetch_add(1, SeqCst);
        if self.case == Case::RevokedDuringOpen {
            self.revoked.store(true, SeqCst);
        }
        let mut read = actual.clone();
        if self.case == Case::CorruptRead {
            // The body and revision metadata disagree.
            read.bytes = b"Never return these bytes".to_vec();
        }
        Some(read)
    }
}
