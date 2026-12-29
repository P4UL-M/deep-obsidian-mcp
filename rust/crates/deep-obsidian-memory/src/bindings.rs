//! Note references for already validated facts. Server adapters supply trusted
//! receipts and the viewer's live grant intersection. No transcript is parsed.

use crate::{Fact, Links, NoteRef, Source, VaultId};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Correlated at the tool boundary. The turn is a vault-local approved source.
/// Session, branch and actor identifiers never enter a public note reference.
#[derive(Clone, PartialEq, Eq)]
pub struct Call {
    pub operation: String,
    pub actor: String,
    pub client: String,
    pub session: String,
    pub branch: String,
    pub turn: Source,
    pub call_id: String,
}

/// Stable physical identity. Delete/recreate must get a fresh incarnation
/// even if both the path and the backend revision happen to be reused.
#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    pub vault_id: VaultId,
    pub mount_generation: u64,
    pub incarnation: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Section {
    pub note: Identity,
    /// Canonical vault-relative locator resolved by the restricted router.
    pub path: String,
    pub anchor: String,
    pub revision: String,
    /// SHA-256 over the exact approved section bytes, without normalization.
    pub digest: [u8; 32],
}

/// A trusted validator selects one specific, relevant section for this
/// assertion. Merely sharing a turn with an operation is insufficient.
#[derive(Clone)]
pub struct Selection {
    assertion: [u8; 32],
    outcome: Outcome,
    call: Call,
    section: Section,
}

impl Selection {
    pub fn new(fact: &Fact, call: Call, section: Section, outcome: Outcome) -> Self {
        Self {
            assertion: fingerprint(fact),
            outcome,
            call,
            section,
        }
    }
}

/// Only successful observations and confirmed commits can issue a receipt.
/// A receipt enables navigation. It grants no authority to establish support.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Consulted,
    Authored,
}

pub struct Receipt {
    pub call: Call,
    pub section: Section,
    pub outcome: Outcome,
    /// Fresh opaque server ID, unrelated to private conversation identifiers.
    pub handle: String,
}

/// Server-owned store. No receipt for pasted output, search, preview,
/// failed, cancelled or uncertain operations. The receipt must be addressed
/// to the authorized destination before exposing any of its metadata.
pub trait Receipts {
    fn authenticated(&self, vault: &VaultId, operation: &str) -> Option<Receipt>;
}

/// Per-request authority. Return only precomputed, current metadata for a
/// permitted operation, audience, healthy feed and unambiguous live section.
/// Missing evidence, conflicts, revocation and outages must all yield None.
pub trait Metadata: Sync {
    fn current(&self, operation: &str, note: &Identity, anchor: &str) -> Option<Section>;
}

/// Actual identity/revision and bytes from the same authorized read.
#[derive(Clone)]
pub struct Read {
    pub section: Section,
    pub bytes: Vec<u8>,
}

#[async_trait]
pub trait Reader: Metadata {
    /// Resolve within the same restricted backend and check access at open.
    async fn read_section(&self, operation: &str, target: &Section) -> Option<Read>;
}

struct Binding {
    assertion: [u8; 32],
    section: Section,
    operation: String,
    fact_id: String,
}

impl Binding {
    fn live(&self, metadata: &dyn Metadata) -> Option<Section> {
        let current =
            metadata.current(&self.operation, &self.section.note, &self.section.anchor)?;
        (current == self.section).then_some(current)
    }
}

fn fingerprint(fact: &Fact) -> [u8; 32] {
    Sha256::digest(serde_json::to_vec(fact).expect("serializable fact")).into()
}

/// Offline binding set indexed by fact revision. One navigational reference
/// per fact. No background searches or writes. The server must retain retirement
/// records across restarts and scope changes when introducing persistence.
#[derive(Default)]
pub struct Bindings {
    by_fact: BTreeMap<(VaultId, String), String>,
    // Tombstones prohibit a redelivered receipt from reusing a retired handle.
    by_handle: BTreeMap<String, Option<Binding>>,
}

impl Bindings {
    pub fn bind(
        &mut self,
        receipts: &impl Receipts,
        fact: &Fact,
        selection: &Selection,
    ) -> Option<()> {
        let call = &selection.call;
        let section = &selection.section;
        if fingerprint(fact) != selection.assertion
            || fact.vault_id != section.note.vault_id
            || !fact.sources.contains(&call.turn)
            || [
                &fact.id,
                &fact.vault_id.0,
                &call.operation,
                &call.actor,
                &call.client,
                &call.session,
                &call.branch,
                &call.call_id,
                &call.turn.source_id,
                &call.turn.revision,
                &section.note.incarnation,
                &section.path,
                &section.anchor,
                &section.revision,
            ]
            .iter()
            .any(|id| id.trim().is_empty())
        {
            return None;
        }
        let receipt = receipts.authenticated(&fact.vault_id, &call.operation)?;
        if receipt.outcome != selection.outcome
            || receipt.call != *call
            || receipt.section != *section
            || receipt.handle.trim().is_empty()
            || self.by_handle.contains_key(&receipt.handle)
        {
            return None;
        }
        self.install(
            receipt.handle,
            Binding {
                assertion: selection.assertion,
                operation: call.operation.clone(),
                section: section.clone(),
                fact_id: fact.id.clone(),
            },
        );
        Some(())
    }

    fn install(&mut self, handle: String, row: Binding) {
        let key = (row.section.note.vault_id.clone(), row.fact_id.clone());
        if let Some(old) = self.by_fact.insert(key, handle.clone()) {
            self.by_handle.insert(old, None);
        }
        self.by_handle.insert(handle, Some(row));
    }

    /// Apply a verified change to this section. Only a proven rename can
    /// preserve an existing handle. An independently revalidated edit to
    /// another section creates a fresh reference to the same exact passage.
    /// A tombstone, ambiguous external move or changed passage retires it.
    pub fn reconcile(&mut self, handle: &str, before: &Section, change: Change) {
        let Some(slot) = self.by_handle.get_mut(handle) else {
            return;
        };
        if !slot.as_ref().is_some_and(|row| row.section == *before) {
            return;
        }
        let mut row = slot.take().expect("verified predecessor");
        self.by_fact
            .remove(&(before.note.vault_id.clone(), row.fact_id.clone()));
        let (after, next) = match change {
            Change::Rename(after) if after.path != before.path => (after, handle.to_owned()),
            Change::Revalidated { section, fresh }
                if section.path == before.path
                    && section.revision != before.revision
                    && !fresh.trim().is_empty()
                    && !self.by_handle.contains_key(&fresh) =>
            {
                (section, fresh)
            }
            _ => return,
        };
        if before.note != after.note
            || before.anchor != after.anchor
            || before.digest != after.digest
            || after.revision.trim().is_empty()
            || after.path.trim().is_empty()
        {
            return;
        }
        row.section = after;
        self.install(next, row);
    }

    pub fn view<'a>(&'a self, metadata: &'a impl Metadata) -> View<'a> {
        View {
            bindings: self,
            metadata,
        }
    }

    /// Explicit follow takes only the server handle, never a caller's path.
    /// Check the exact bytes and reauthorize again after the asynchronous read.
    pub async fn follow(&self, reader: &impl Reader, handle: &str) -> Option<Vec<u8>> {
        let binding = self.by_handle.get(handle)?.as_ref()?;
        let target = binding.live(reader)?;
        let actual = reader.read_section(&binding.operation, &target).await?;
        if actual.section != target
            || <[u8; 32]>::from(Sha256::digest(&actual.bytes)) != target.digest
        {
            return None;
        }
        binding.live(reader)?;
        Some(actual.bytes)
    }
}

/// Supplied only by an authenticated backend change processor. Watcher hints
/// are insufficient to establish continuity.
pub enum Change {
    Rename(Section),
    Revalidated { section: Section, fresh: String },
    Retire,
}

pub struct View<'a> {
    bindings: &'a Bindings,
    metadata: &'a dyn Metadata,
}

impl Links for View<'_> {
    fn pointer(&self, fact: &Fact) -> Option<NoteRef> {
        let handle = self
            .bindings
            .by_fact
            .get(&(fact.vault_id.clone(), fact.id.clone()))?;
        let row = self.bindings.by_handle.get(handle)?.as_ref()?;
        if row.assertion != fingerprint(fact) {
            return None;
        }
        let current = row.live(self.metadata)?;
        Some(NoteRef {
            vault_id: current.note.vault_id,
            handle: handle.clone(),
            path: current.path,
            anchor: current.anchor,
            revision: current.revision,
        })
    }
}
