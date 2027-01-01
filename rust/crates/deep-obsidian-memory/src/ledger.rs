//! Transactional capture of approved, authenticated contributions.
//!
//! The caller owns authentication, opt-in and policy. Each `permit` callback
//! must consult live rights for that operation, fail closed, and run under a
//! policy generation guard through commit. SQLite cannot fence an independent
//! control database. Neither access grants nor credentials enter the ledger.

use crate::{Source, VaultId};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::{fs::OpenOptions, ops::Range, path::Path, time::Duration};

mod jobs;
mod native;
pub use jobs::Lease;
pub use native::{NativeMemory, Outcome, Progress, Worker};

#[cfg(test)]
mod tests;

#[derive(thiserror::Error, Debug, Eq, PartialEq)]
pub enum Error {
    #[error("invalid or unapproved segment")]
    Invalid,
    #[error("access or source unavailable")]
    Unavailable,
    #[error("conflicting delivery or parent revision")]
    Conflict,
    #[error("expired or superseded job")]
    Stale,
    #[error("retry delivery without advancing the cursor")]
    Backpressure,
    #[error("local model unavailable or invalid response")]
    UnavailableModel,
    #[error("memory store unavailable")]
    Storage,
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
        match e.sqlite_error_code() {
            Some(DatabaseBusy | DatabaseLocked) => Self::Backpressure,
            _ => Self::Storage,
        }
    }
}

type Result<T> = std::result::Result<T, Error>;

// Provisional bound for the isolated replay. Counts leased work as well.
const MAX_PENDING_PER_VAULT: usize = 512;

/// One approved slice of a sealed, visible message. Supply policy exclusions
/// (e.g. credentials) in byte offsets on the *same* UTF-8 bytes. This enforces
/// selection, not secret detection. A mixed segment needs a new, safe selection.
pub struct Approved<'a>(&'a str);

impl<'a> Approved<'a> {
    pub fn select(
        visible: &'a str,
        range: Range<usize>,
        excluded: &[Range<usize>],
    ) -> Result<Self> {
        let text = visible.get(range.clone()).ok_or(Error::Invalid)?;
        if text.len() > 8192 || text.trim().is_empty() || text.contains('\0') {
            return Err(Error::Invalid);
        }
        for span in excluded {
            if visible.get(span.clone()).is_none()
                || span.is_empty()
                || (range.start < span.end && span.start < range.end)
            {
                return Err(Error::Invalid);
            }
        }
        Ok(Self(text))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    User,
    AssistantFinal,
}

impl Speaker {
    fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::AssistantFinal => "assistant_final",
        }
    }
}

/// A destination-approved contribution. Use fresh opaque keys local to that
/// vault. The message key names one message in its installation, session,
/// branch and turn. A transport retry must reuse both keys and observed time.
pub struct Segment<'a> {
    pub destination: &'a VaultId,
    pub message_key: [u8; 16],
    pub revision_key: [u8; 16],
    pub parent: Option<&'a Source>,
    pub speaker: Speaker,
    pub observed_at: i64,
    pub excerpt: Approved<'a>,
}

/// Immutable bytes as retained for this audience. All offsets are relative to
/// this excerpt. Verify quotes against these exact bytes before attribution.
pub struct Evidence {
    pub vault: VaultId,
    pub source: Source,
    pub parent: Option<Source>,
    pub contributor: String,
    pub speaker: Speaker,
    pub observed_at: i64,
    pub recorded_at: i64,
    pub text: String,
    pub digest: [u8; 32],
}

impl Evidence {
    pub fn verifies(&self, range: Range<usize>, quote: &str) -> bool {
        !quote.is_empty()
            && self.text.get(range) == Some(quote)
            && digest(&self.text) == self.digest
    }
}

fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// Trusted validity supplied by the caller in UTC seconds. Unknown bounds
/// stay unknown. Neither ingest time nor a guessed date fills in missing data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Validity {
    pub from: Option<i64>,
    pub until: Option<i64>,
}

pub struct Ledger(Connection);

// A v5 sandbox opened before the opt-in extension has no edge table.
fn has_citations(db: &Connection) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='cited_relations'",
        )?
        .exists([])?)
}

fn check(permit: &impl Fn(&VaultId, &str) -> bool, vault: &VaultId, actor: &str) -> Result<()> {
    if vault.0.trim().is_empty() || actor.trim().is_empty() || !permit(vault, actor) {
        return Err(Error::Unavailable);
    }
    Ok(())
}

impl Ledger {
    /// The caller must provide a private, persistent local directory outside
    /// every vault, index and rebuild target. Never pass a client-supplied path.
    pub fn open(state_dir: &Path) -> Result<Self> {
        // macOS commonly aliases /private/var under /var. Resolve the trusted
        // parent only; SQLite must reject a symlink at the final component.
        let path = state_dir
            .canonicalize()
            .map_err(|_| Error::Storage)?
            .join("memory.sqlite");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(_) => return Err(Error::Storage),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = path.symlink_metadata().map_err(|_| Error::Storage)?;
            if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
                return Err(Error::Storage);
            }
        }
        let mut db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let identity: (i64, i64) = tx.query_row(
            "SELECT application_id, user_version FROM pragma_application_id, pragma_user_version",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        match identity {
            (0, 0) if !tx.prepare("SELECT 1 FROM sqlite_schema")?.exists([])? => {
                tx.execute_batch(include_str!("ledger/schema.sql"))?;
            }
            (1_146_047_794, 1..=5) => (),
            _ => return Err(Error::Storage),
        }
        if identity.1 < 2 {
            tx.execute_batch(include_str!("ledger/facts.sql"))?;
        }
        if identity.1 < 3 {
            tx.execute_batch(include_str!("ledger/entities.sql"))?;
        }
        if identity.1 < 4 {
            tx.execute_batch(include_str!("ledger/causes.sql"))?;
        }
        if identity.1 < 5 {
            tx.execute_batch(include_str!("ledger/comparisons.sql"))?;
        }
        // A fresh sandbox can opt into citations. Do not silently migrate
        // existing journals or synthesize anchors from old messages.
        if identity.1 == 0 {
            tx.execute_batch(include_str!("ledger/citations.sql"))?;
        }
        tx.commit()?;
        let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        if mode != "wal" {
            return Err(Error::Storage);
        }
        db.execute_batch("PRAGMA synchronous=FULL;")?;
        Ok(Self(db))
    }

    /// Return the original receipt on identical replay, even after a later
    /// correction. Only a new child of the current head can replace its job.
    pub fn accept(
        &mut self,
        actor: &str,
        segment: Segment<'_>,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<Source> {
        self.accept_scoped(actor, segment, None, permit)
    }

    pub fn accept_scoped(
        &mut self,
        actor: &str,
        segment: Segment<'_>,
        project_id: Option<&str>,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<Source> {
        self.accept_dated(
            actor,
            segment,
            project_id,
            Validity::default(),
            None,
            permit,
        )
    }

    fn accept_dated(
        &mut self,
        actor: &str,
        segment: Segment<'_>,
        project_id: Option<&str>,
        valid: Validity,
        reference: Option<&Source>,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<Source> {
        if valid.from.zip(valid.until).is_some_and(|(lo, hi)| lo >= hi) {
            return Err(Error::Invalid);
        }
        if project_id.is_some_and(|p| p.trim().is_empty() || p.len() > 256) {
            return Err(Error::Invalid);
        }
        let vault = segment.destination;
        check(&permit, vault, actor)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let message: Option<(String, Option<String>, String)> = tx
            .query_row(
                "SELECT source, head, speaker FROM messages WHERE vault=? AND actor=? AND message_key=?",
                params![vault.0, actor, segment.message_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let mut segment = segment;
        if let Some(target) = reference {
            if segment.speaker != Speaker::User || !has_citations(&tx)? {
                return Err(Error::Unavailable);
            }
            // Bind retries to the exact approved receipt without persisting
            // an extra copy after erasure, even if the body is unchanged.
            let mut key = Sha256::new();
            key.update(segment.revision_key);
            for item in [&target.source_id, &target.revision] {
                if item.is_empty() || item.len() > 256 {
                    return Err(Error::Invalid);
                }
                key.update((item.len() as u64).to_le_bytes());
                key.update(item.as_bytes());
            }
            segment.revision_key.copy_from_slice(&key.finalize()[..16]);
        }
        let hash = digest(segment.excerpt.0);
        let source_id = match message {
            Some((_, None, _)) => return Err(Error::Unavailable),
            Some((id, Some(head), speaker)) => {
                if !tx.query_row(
                    "SELECT project_id IS ? FROM messages WHERE vault=? AND source=?",
                    params![project_id, vault.0, id],
                    |r| r.get::<_, bool>(0),
                )? {
                    return Err(Error::Conflict);
                }
                if speaker != segment.speaker.label()
                    || segment.parent.is_some_and(|p| p.source_id != id)
                {
                    return Err(Error::Conflict);
                }
                let previous = tx
                    .query_row(
                        "SELECT revision, digest=? AND observed_at=? AND parent IS ? AND valid_from IS ? AND valid_until IS ?
                         FROM revisions WHERE vault=? AND source=? AND revision_key=?",
                        params![
                            hash,
                            segment.observed_at,
                            segment.parent.map(|p| &p.revision),
                            valid.from,valid.until,
                            vault.0,
                            id,
                            segment.revision_key
                        ],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
                    )
                    .optional()?;
                if let Some((revision, matches)) = previous {
                    if !matches {
                        return Err(Error::Conflict);
                    }
                    check(&permit, vault, actor)?;
                    return Ok(Source {
                        source_id: id,
                        revision,
                    });
                }
                if segment.parent.map(|p| &p.revision) != Some(&head) {
                    return Err(Error::Conflict);
                }
                id
            }
            None if segment.parent.is_some() => return Err(Error::Conflict),
            None => tx.query_row(
                "INSERT INTO messages(vault, actor, message_key, speaker, project_id, source)
                     VALUES (?, ?, ?, ?, ?, lower(hex(randomblob(16)))) RETURNING source",
                params![
                    vault.0,
                    actor,
                    segment.message_key,
                    segment.speaker.label(),
                    project_id
                ],
                |r| r.get(0),
            )?,
        };
        let full = tx.query_row(
            "SELECT count(*)>=? AND count(*) FILTER (WHERE source=?)=0
             FROM jobs WHERE vault=?",
            params![MAX_PENDING_PER_VAULT, source_id, vault.0],
            |r| r.get::<_, bool>(0),
        )?;
        if full {
            return Err(Error::Backpressure);
        }
        let revision: String = tx.query_row(
            "INSERT INTO revisions(vault, source, revision, revision_key, parent,
                                   observed_at, excerpt, digest, valid_from, valid_until)
             VALUES (?, ?, lower(hex(randomblob(16))), ?, ?, ?, ?, ?, ?, ?) RETURNING revision",
            params![
                vault.0,
                source_id,
                segment.revision_key,
                segment.parent.map(|p| &p.revision),
                segment.observed_at,
                segment.excerpt.0,
                hash,
                valid.from,
                valid.until
            ],
            |r| r.get(0),
        )?;
        if let Some(target) = reference {
            // Require one unambiguous user assertion in an earlier, committed
            // head. The receipt is resolved only in the authorized destination.
            let n = tx.execute(
                "INSERT INTO cited_relations(vault,source,revision,target)
                 SELECT a.vault,?1,?2,min(a.id) FROM assertions a
                 JOIN messages m USING(vault,source)
                 WHERE a.vault=?3 AND a.source=?4 AND a.revision=?5 AND a.source<>?1
                   AND m.head=a.revision AND m.project_id IS ?6 AND m.speaker='user'
                 GROUP BY a.vault HAVING count(*)=1",
                params![
                    source_id,
                    revision,
                    vault.0,
                    target.source_id,
                    target.revision,
                    project_id
                ],
            )?;
            if n != 1 {
                return Err(Error::Unavailable);
            }
        }
        tx.execute(
            "UPDATE messages SET head=? WHERE vault=? AND source=?",
            params![revision, vault.0, source_id],
        )?;
        tx.execute(
            "INSERT INTO jobs(vault, source, revision) VALUES (?, ?, ?)
             ON CONFLICT(vault, source) DO UPDATE SET revision=excluded.revision,
               lease=NULL, deadline=NULL, attempts=0, failure=NULL",
            params![vault.0, source_id, revision],
        )?;
        check(&permit, vault, actor)?;
        tx.commit()?;
        Ok(Source {
            source_id,
            revision,
        })
    }

    /// Explicit history read. Check the current *reader*, including when the
    /// author has since left the shared vault. Never substitute the latest text.
    pub fn read(
        &self,
        vault: &VaultId,
        reader: &str,
        source: &Source,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<Evidence> {
        check(&permit, vault, reader)?;
        let evidence = evidence(&self.0, vault, source)?;
        check(&permit, vault, reader)?;
        Ok(evidence)
    }

    /// Remove every local revision and job for one message. Keep only the
    /// opaque message binding to fence stale deliveries. External erasure,
    /// backups and physical WAL reclamation are separate lifecycle steps.
    pub fn forget(
        &mut self,
        vault: &VaultId,
        operator: &str,
        source: &Source,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<()> {
        self.remove(vault, operator, source, false, permit)
    }

    fn remove(
        &mut self,
        vault: &VaultId,
        operator: &str,
        source: &Source,
        own_head: bool,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<()> {
        check(&permit, vault, operator)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE messages SET head=NULL WHERE vault=? AND source=?
             AND (?=0 OR (actor=? AND head=? AND speaker='user'))",
            params![
                vault.0,
                source.source_id,
                own_head,
                operator,
                source.revision
            ],
        )?;
        if changed != 1 {
            return Err(Error::Unavailable);
        }
        tx.execute(
            "DELETE FROM revisions WHERE vault=? AND source=?",
            params![vault.0, source.source_id],
        )?;
        // A replay tombstone needs no public handle. Keep the handle only
        // while it still attributes another live message in this vault.
        tx.execute(
            "DELETE FROM contributor_handles WHERE vault=?1
             AND actor=(SELECT actor FROM messages WHERE vault=?1 AND source=?2)
             AND NOT EXISTS(SELECT 1 FROM messages m WHERE m.vault=?1
                 AND m.actor=contributor_handles.actor AND m.head IS NOT NULL)",
            params![vault.0, source.source_id],
        )?;
        check(&permit, vault, operator)?;
        tx.commit()?;
        Ok(())
    }
}

fn evidence(db: &Connection, vault: &VaultId, source: &Source) -> Result<Evidence> {
    let row = db
        .query_row(
            "SELECT actor, speaker, observed_at, recorded_at, excerpt, digest, parent
             FROM revisions JOIN messages USING (vault, source)
             WHERE vault=? AND source=? AND revision=? AND head IS NOT NULL",
            params![vault.0, source.source_id, source.revision],
            |r| {
                let speaker = match r.get::<_, String>(1)?.as_str() {
                    "user" => Speaker::User,
                    "assistant_final" => Speaker::AssistantFinal,
                    _ => return Err(rusqlite::Error::InvalidQuery),
                };
                Ok(Evidence {
                    vault: vault.clone(),
                    source: source.clone(),
                    parent: r.get::<_, Option<String>>(6)?.map(|revision| Source {
                        source_id: source.source_id.clone(),
                        revision,
                    }),
                    contributor: r.get(0)?,
                    speaker,
                    observed_at: r.get(2)?,
                    recorded_at: r.get(3)?,
                    text: r.get(4)?,
                    digest: r.get(5)?,
                })
            },
        )
        .optional()?
        .ok_or(Error::Unavailable)?;
    if digest(&row.text) != row.digest {
        return Err(Error::Storage);
    }
    Ok(row)
}
