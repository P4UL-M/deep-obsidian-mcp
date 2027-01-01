//! Isolated memory profile store. Only durable capture runs on the input path.
//! A worker leases one head, releases SQLite for inference, then atomically
//! publishes the complete projection if the lease and authorization still hold.
use super::{check, Error, Evidence, Ledger, Result, Segment, Validity};
use crate::{extract::Claim, Encoder, OpenAiExtractor, Source, VaultId};
use rusqlite::{params, Connection};
use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};

mod citations;
mod comparisons;
mod entities;
mod search;
mod worker;
pub use worker::Worker;

#[derive(Clone)]
pub struct NativeMemory {
    ledger: Arc<Mutex<Ledger>>,
    encoder: Option<Encoder>,
    wake: Arc<tokio::sync::Notify>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Outcome {
    Idle,
    Indexed(usize),
}

#[derive(Debug, Eq, PartialEq)]
pub struct Progress {
    pub queued: usize,
    pub leased: usize,
    pub exhausted: usize,
    pub committed: usize,
}

impl NativeMemory {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self {
            ledger: Arc::new(Mutex::new(Ledger::open(path)?)),
            encoder: None,
            wake: Arc::new(tokio::sync::Notify::new()),
        })
    }

    /// Bind one isolated database to a trusted set of storage incarnations.
    /// Refuse to adopt a populated, unbound journal. The operator rotates
    /// profile IDs whenever a storage incarnation changes, including restores.
    pub fn open_bound(path: &Path, fingerprint: [u8; 32]) -> Result<Self> {
        let engine = Self::open(path)?;
        {
            let mut store = engine.store()?;
            let tx = store
                .0
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS profile_binding (
                id INTEGER PRIMARY KEY CHECK(id=1), digest BLOB NOT NULL CHECK(length(digest)=32)
            ) STRICT;",
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO profile_binding(id,digest)
                        SELECT 1,? WHERE NOT EXISTS(SELECT 1 FROM messages)",
                [fingerprint],
            )?;
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM profile_binding WHERE id=1 AND digest=?)",
                [fingerprint],
                |r| r.get::<_, bool>(0),
            )? {
                return Err(Error::Unavailable);
            }
            tx.commit()?;
        }
        Ok(engine)
    }

    /// Legacy sandboxes remain readable without mutating their schema.
    pub fn supports_citations(&self) -> Result<bool> {
        super::has_citations(&self.store()?.0)
    }

    pub fn with_encoder(mut self, encoder: Encoder) -> Self {
        self.encoder = Some(encoder);
        self
    }

    /// Spawn a worker for a fixed policy on the current Tokio runtime.
    /// For mutable memberships, pass a live policy generation to
    /// [Self::start_fenced_worker] to invalidate even revoke-and-regrant races.
    pub fn start_worker(
        &self,
        extractor: OpenAiExtractor,
        permit: impl Fn(&VaultId, &str) -> bool + Send + Sync + 'static,
    ) -> Worker {
        self.start_fenced_worker(extractor, permit, || Some(0))
    }

    fn store(&self) -> Result<MutexGuard<'_, Ledger>> {
        self.ledger.lock().map_err(|_| Error::Storage)
    }

    pub fn retain(
        &self,
        actor: &str,
        segment: Segment<'_>,
        project: Option<&str>,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<Source> {
        self.retain_dated(actor, segment, project, Validity::default(), permit)
    }

    pub fn retain_dated(
        &self,
        actor: &str,
        segment: Segment<'_>,
        project: Option<&str>,
        valid: Validity,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<Source> {
        self.retain_citing(actor, segment, project, valid, None, permit)
    }

    /// The caller must fence read and write authority on this same vault.
    /// Reference is independent from the correction parent, never a grant.
    pub fn retain_citing(
        &self,
        actor: &str,
        segment: Segment<'_>,
        project: Option<&str>,
        valid: Validity,
        reference: Option<&Source>,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<Source> {
        let receipt = self
            .store()?
            .accept_dated(actor, segment, project, valid, reference, permit)?;
        self.wake.notify_one();
        Ok(receipt)
    }

    pub fn forget(
        &self,
        vault: &VaultId,
        actor: &str,
        source: &Source,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<()> {
        self.store()?.forget(vault, actor, source, permit)
    }

    /// Authenticated self-service erasure. Ownership and the current revision
    /// are checked inside the same transaction that removes all projections.
    pub fn forget_own(
        &self,
        vault: &VaultId,
        actor: &str,
        source: &Source,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<()> {
        self.store()?.remove(vault, actor, source, true, permit)
    }

    pub fn progress(
        &self,
        vault: &VaultId,
        actor: &str,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<Progress> {
        check(&permit, vault, actor)?;
        let result = self.store()?.0.query_row(
            "SELECT count(*) FILTER(WHERE attempts<5 AND coalesce(deadline,0)<=unixepoch()),
                    count(*) FILTER(WHERE deadline>unixepoch()),
                    count(*) FILTER(WHERE attempts>=5 AND coalesce(deadline,0)<=unixepoch()),
                    (SELECT count(*) FROM committed c JOIN messages USING(vault,source)
                     WHERE vault=?1 AND actor=?2 AND head=c.revision)
             FROM jobs JOIN messages USING(vault,source) WHERE vault=?1 AND actor=?2",
            params![vault.0, actor],
            |r| {
                Ok(Progress {
                    queued: r.get(0)?,
                    leased: r.get(1)?,
                    exhausted: r.get(2)?,
                    committed: r.get(3)?,
                })
            },
        )?;
        check(&permit, vault, actor)?;
        Ok(result)
    }

    /// Recheck the lease before each separate model dispatch. A superseded or
    /// erased turn cannot authorize sending its old quotes to a second model.
    fn validate_dispatch(
        &self,
        lease: &super::Lease,
        permit: &impl Fn(&VaultId, &str) -> bool,
    ) -> Result<()> {
        let row = lease.evidence();
        let live = self.store()?.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE vault=? AND source=? AND revision=?
                           AND lease=? AND deadline>unixepoch())",
            params![
                row.vault.0,
                row.source.source_id,
                row.source.revision,
                lease.token
            ],
            |r| r.get::<_, bool>(0),
        )?;
        if !live {
            return Err(Error::Stale);
        }
        check(permit, &row.vault, &row.contributor)
    }

    /// The caller schedules by authenticated contributor and destination. An
    /// idle result means no runnable work, including during another lease.
    pub async fn work_one(
        &self,
        vault: &VaultId,
        actor: &str,
        extractor: &OpenAiExtractor,
        permit: impl Fn(&VaultId, &str) -> bool + Sync,
    ) -> Result<Outcome> {
        let Some(lease) = self.store()?.claim(vault, actor, &permit)? else {
            return Ok(Outcome::Idle);
        };
        let row = lease.evidence();
        let projection = async {
            self.validate_dispatch(&lease, &permit)?;
            let claims = extractor
                .extract(row)
                .await
                .map_err(|_| Error::UnavailableModel)?;
            let quotes = claims
                .iter()
                .map(|c| &row.text[c.span.clone()])
                .collect::<Vec<_>>();
            self.validate_dispatch(&lease, &permit)?;
            let vectors = match &self.encoder {
                Some(encoder) => encoder
                    .encode(&quotes)
                    .await
                    .map_err(|_| Error::UnavailableModel)?,
                None => Vec::new(),
            };
            Ok((claims, vectors))
        }
        .await;
        let (claims, vectors) = match projection {
            Ok(data) => data,
            Err(error) => {
                let changed=self.store()?.0.execute(
                    "UPDATE jobs SET lease=NULL,deadline=NULL,failure='projection'
                     WHERE vault=? AND source=? AND revision=? AND lease=? AND deadline>unixepoch()",
                    params![vault.0,row.source.source_id,row.source.revision,lease.token])?;
                return Err(if changed == 1 { error } else { Error::Stale });
            }
        };
        self.store()?.finish_with(&lease, permit, |db| {
            project(
                db,
                row,
                &claims,
                &vectors,
                self.encoder.as_ref(),
                &extractor.model,
            )
        })?;
        Ok(Outcome::Indexed(claims.len()))
    }
}

fn project(
    db: &Connection,
    row: &Evidence,
    claims: &[Claim],
    vectors: &[Vec<f32>],
    encoder: Option<&Encoder>,
    model: &str,
) -> Result<()> {
    let source = &row.source;
    let mut ids = Vec::with_capacity(claims.len());
    for (i, claim) in claims.iter().enumerate() {
        let span = claim.span.clone();
        let quote = row.text.get(span.clone()).ok_or(Error::Invalid)?;
        if !row.verifies(span.clone(), quote) {
            return Err(Error::Invalid);
        }
        let vector = vectors.get(i).map(|values| {
            values
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect::<Vec<_>>()
        });
        let group = claim.group.map(|n| format!("{}:{n}", source.revision));
        let id:i64=db.query_row(
            "INSERT INTO assertions(vault,source,revision,start_byte,end_byte,kind,status,conflict_group,vector,encoder)
             VALUES(?,?,?,?,?,?,?,?,?,?) RETURNING id",
            params![row.vault.0,source.source_id,source.revision,span.start,span.end,
                serde_json::to_string(&claim.kind).map_err(|_|Error::Invalid)?,
                serde_json::to_string(&claim.status).map_err(|_|Error::Invalid)?,
                group,vector,encoder.map(|e|&e.model)],|r|r.get(0))?;
        db.execute(
            "INSERT INTO assertion_terms(rowid,terms) VALUES(?,?)",
            params![id, quote],
        )?;
        if claim.kind == crate::Kind::Preference && claim.status == crate::Status::Confirmed {
            let normalized = quote.trim_end_matches('.').to_lowercase();
            db.execute(
                "INSERT INTO preferences(assertion,signature) VALUES(?,?)",
                params![id, super::digest(&normalized)],
            )?;
        }
        if let Some(pair) = &claim.comparison {
            comparisons::index(db, id, pair)?;
        }
        if let Some((kind, span)) = &claim.citation {
            if !super::has_citations(db)? {
                return Err(Error::Unavailable);
            }
            let proof = row.text.get(span.clone()).ok_or(Error::Invalid)?;
            if !row.verifies(span.clone(), proof) {
                return Err(Error::Invalid);
            }
            // Erasure may remove the anchor while extraction runs. Never
            // recreate it or substitute a new head based on matching text.
            db.execute(
                "UPDATE cited_relations SET subject=?,kind=?,proof_start=?,proof_end=?
                WHERE vault=? AND source=? AND revision=? AND subject IS NULL",
                params![
                    id,
                    serde_json::to_value(kind)
                        .map_err(|_| Error::Invalid)?
                        .as_str()
                        .ok_or(Error::Invalid)?,
                    span.start,
                    span.end,
                    row.vault.0,
                    source.source_id,
                    source.revision
                ],
            )?;
        }
        ids.push(id);
        entities::index(db, id, claim, quote)?;
        for label in &claim.entities {
            let name = label
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            db.execute(
                "INSERT OR IGNORE INTO mentions(assertion,name,label) VALUES(?,?,?)",
                params![id, name, label],
            )?;
        }
    }
    // Forward references are possible. Resolve only inside this transaction
    // and this approved revision, after all selected spans have IDs.
    for (claim, proof) in claims.iter().zip(&ids) {
        if let Some((cause, effect)) = &claim.causal {
            let local = |span: &std::ops::Range<usize>| {
                claims
                    .iter()
                    .position(|c| &c.span == span)
                    .map(|i| ids[i])
                    .ok_or(Error::Invalid)
            };
            db.execute(
                "INSERT INTO causal_edges(proof,cause,effect) VALUES(?,?,?)",
                params![proof, local(cause)?, local(effect)?],
            )?;
        }
    }
    db.execute(
        "INSERT INTO committed(vault,source,revision,model) VALUES(?,?,?,?)",
        params![row.vault.0, source.source_id, source.revision, model],
    )?;
    Ok(())
}
