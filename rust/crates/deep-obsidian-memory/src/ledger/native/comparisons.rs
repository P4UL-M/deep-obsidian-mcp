//! A materialized set of explicit, opposing choices. The fenced worker keys
//! each source independently. Corrections, dates and erasure use exactly the
//! ledger visibility of the supporting assertions, never a cached winner.
use super::{Connection, Error, Result};
use crate::{extract::Comparison, Fact, PreferenceObservation, PreferenceReceipt, PreferenceState};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn index(db: &Connection, id: i64, pair: &Comparison) -> Result<()> {
    let (active, alternate) = (&pair.preferred, &pair.alternative);
    let (first, second) = if active < alternate {
        (active, alternate)
    } else {
        (alternate, active)
    };
    // Inputs are validated single tokens. The stored handle is random and
    // scoped to a contributor in a single vault. Projects may contain any text.
    let (actor, project): (String, Option<String>) = db.query_row(
        "SELECT h.handle,m.project_id FROM assertions a
         JOIN messages m USING(vault,source)
         JOIN contributor_handles h USING(vault,actor)
         WHERE a.id=? AND m.speaker='user'",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let key = serde_json::to_string(&(actor, project, &pair.context, first, second))
        .map_err(|_| Error::Invalid)?;
    let slot = super::super::digest(&key);
    db.execute(
        "INSERT INTO preference_observations(slot,context,first_choice,second_choice)
         VALUES(?,?,?,?) ON CONFLICT(slot) DO NOTHING",
        params![slot, pair.context, first, second],
    )?;
    let observation: String = db.query_row(
        "SELECT id FROM preference_observations WHERE slot=?",
        [slot],
        |r| r.get(0),
    )?;
    db.execute(
        "INSERT INTO preference_episodes(assertion,observation,picks_first) VALUES(?,?,?)",
        params![id, observation, active == first],
    )?;
    Ok(())
}

#[derive(Default)]
pub(super) struct Snapshot {
    members: BTreeMap<String, String>,
    observations: BTreeMap<String, PreferenceObservation>,
}

impl Snapshot {
    pub(super) fn include(
        &mut self,
        fact: &Fact,
        slot: String,
        context: String,
        preferred: String,
        alternative: String,
    ) {
        self.members.insert(fact.id.clone(), slot.clone());
        let observation =
            self.observations
                .entry(slot.clone())
                .or_insert_with(|| PreferenceObservation {
                    id: slot,
                    context,
                    state: PreferenceState::Reported,
                    evidence: vec![],
                });
        observation.evidence.push(PreferenceReceipt {
            source: fact.sources[0].clone(),
            time: fact.time.clone(),
            value: fact.value.clone(),
            preferred,
            alternative,
        });
    }

    /// The complete snapshot was loaded before ranking. A match for either
    /// direction must carry the other side, even when it scored poorly.
    pub(super) fn attach(&mut self, fact: &mut Fact) -> bool {
        let Some(slot) = self.members.get(&fact.id) else {
            return true;
        };
        let Some(mut observation) = self.observations.remove(slot) else {
            return false;
        };
        let first = &observation.evidence[0].preferred;
        let mut sources = BTreeSet::new();
        for proof in &observation.evidence {
            sources.insert(&proof.source.source_id);
            if &proof.preferred != first {
                observation.state = PreferenceState::Conflicting;
            }
        }
        if sources.len() >= 2 && observation.state != PreferenceState::Conflicting {
            observation.state = PreferenceState::Repeated;
        }
        fact.preference = Some(observation);
        true
    }
}
