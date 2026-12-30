//! Durable, single-message leases for synthetic workers.
use super::{check, evidence, Error, Evidence, Ledger, Result};
use crate::{Source, VaultId};
use rusqlite::{params, OptionalExtension, TransactionBehavior};

pub struct Lease {
    evidence: Evidence,
    token: [u8; 16],
}

impl Lease {
    pub fn evidence(&self) -> &Evidence {
        &self.evidence
    }
}

impl Ledger {
    /// Recover the earliest runnable job for a designated contributor. Release
    /// the transaction before returning any input to the caller. Workers must
    /// recheck policy before dispatch and must never persist the lease payload.
    pub fn claim(
        &mut self,
        vault: &VaultId,
        actor: &str,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<Option<Lease>> {
        check(&permit, vault, actor)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let next = tx
            .query_row(
                "UPDATE jobs SET lease=randomblob(16), deadline=unixepoch()+60, attempts=attempts+1
                 WHERE rowid=(
                     SELECT j.rowid FROM messages m JOIN jobs j USING (vault, source)
                     WHERE m.vault=? AND m.actor=? AND m.head=j.revision
                       AND (j.deadline IS NULL OR j.deadline<=unixepoch())
                     ORDER BY j.rowid LIMIT 1
                 ) RETURNING source, revision, lease",
                params![vault.0, actor],
                |r| {
                    Ok((
                        Source {
                            source_id: r.get(0)?,
                            revision: r.get(1)?,
                        },
                        r.get(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((source, token)) = next else {
            return Ok(None);
        };
        let row = evidence(&tx, vault, &source)?;
        check(&permit, vault, actor)?;
        tx.commit()?;
        Ok(Some(Lease {
            evidence: row,
            token,
        }))
    }

    /// Acknowledge local work only. A future adapter must bind validated
    /// outcomes and downstream intents inside this transaction before ack.
    pub fn finish(&mut self, lease: &Lease, permit: impl Fn(&VaultId, &str) -> bool) -> Result<()> {
        let actor = &lease.evidence.contributor;
        let vault = &lease.evidence.vault;
        check(&permit, vault, actor)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let source = &lease.evidence.source;
        let done = tx.execute(
            "DELETE FROM jobs WHERE vault=? AND source=? AND revision=?
               AND lease=? AND deadline>unixepoch()",
            params![vault.0, source.source_id, source.revision, lease.token],
        )?;
        if done != 1 {
            return Err(Error::Stale);
        }
        check(&permit, vault, actor)?;
        tx.commit()?;
        Ok(())
    }
}
