use super::{citations, comparisons, entities, NativeMemory};
use crate::{
    fusion::{rank_window, Candidate},
    ledger::{evidence, Error, Result},
    matcher::Matcher,
    Fact, FactProvider, Page, Query, Source, Timeline, Unavailable, VaultId,
};
use async_trait::async_trait;
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, BTreeSet};

#[async_trait]
impl FactProvider for NativeMemory {
    async fn recall(
        &self,
        vault: &VaultId,
        query: &Query,
        limit: usize,
    ) -> std::result::Result<Page, Unavailable> {
        // A single-threaded loopback model can be busy projecting the
        // previous delta. Preserve authorized lexical hits, signal partial
        // coverage and avoid letting an absent vector settle disputes.
        let (vector, degraded) = match &self.encoder {
            Some(encoder) => match encoder.encode(&[&query.query]).await {
                Ok(mut vectors) => (vectors.pop(), false),
                Err(_) => (None, true),
            },
            None => (None, false),
        };
        let db = self.clone();
        let profile = vault.clone();
        let request = query.clone();
        tokio::task::spawn_blocking(move || {
            let mut store = db.store()?;
            let tx = store.0.transaction()?;
            let mut page = search(
                &tx,
                &profile,
                &request,
                limit,
                db.encoder.as_ref().map(|e| e.model.as_str()),
                vector.as_deref(),
            )?;
            page.partial |= degraded;
            tx.commit()?;
            Ok::<_, Error>(page)
        })
        .await
        .map_err(|_| Unavailable)?
        .map_err(|_| Unavailable)
    }
}

fn decode(bytes: Vec<u8>) -> Result<Vec<f32>> {
    let (words, tail) = bytes.as_chunks::<4>();
    if !tail.is_empty() || words.is_empty() || words.len() > 4096 {
        return Err(Error::Storage);
    }
    Ok(words.iter().copied().map(f32::from_le_bytes).collect())
}

// Exact, bounded vector scan for small profiles. Apply all visibility predicates
// before the candidate budget or any graph expansion. One snapshot per vault.
fn search(
    db: &Connection,
    vault: &VaultId,
    query: &Query,
    limit: usize,
    encoder: Option<&str>,
    vector: Option<&[f32]>,
) -> Result<Page> {
    const WINDOW: usize = 512;
    let matcher = Matcher::new(&query.query);
    let terms = matcher.terms();
    if terms.is_empty() {
        return Ok(Page {
            facts: vec![],
            partial: false,
        });
    }
    let expression = terms
        .iter()
        .take(48)
        .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ");
    let mut edges = if crate::ledger::has_citations(db)?
        && db
            .prepare_cached("SELECT 1 FROM cited_relations WHERE vault=? AND subject IS NOT NULL")?
            .exists([&vault.0])?
    {
        Some(db.prepare(
            "SELECT target,kind,proof_start,proof_end FROM cited_relations
         WHERE subject=?1 AND vault=?2 AND source=?3 AND revision=?4",
        )?)
    } else {
        None
    };
    let mut indices = BTreeMap::new();
    let mut pending = Vec::new();
    let mut statement=db.prepare(
        "SELECT a.id,a.source,a.revision,a.start_byte,a.end_byte,a.kind,a.status,a.conflict_group,
                m.project_id,child.recorded_at,CASE WHEN a.encoder=?1 THEN a.vector END,
                r.valid_from,r.valid_until,profile.signature,e.kind,e.name,e.alias,
                cause.start_byte,cause.end_byte,effect.start_byte,effect.end_byte,
                contributor.handle,obs.id,obs.context,
                CASE WHEN episode.picks_first THEN obs.first_choice ELSE obs.second_choice END,
                CASE WHEN episode.picks_first THEN obs.second_choice ELSE obs.first_choice END
         FROM assertions a
         JOIN revisions r USING(vault,source,revision)
         JOIN messages m USING(vault,source)
         JOIN contributor_handles contributor USING(vault,actor)
         LEFT JOIN preference_episodes episode ON episode.assertion=a.id
         LEFT JOIN preference_observations obs ON obs.id=episode.observation
         LEFT JOIN revisions child ON child.vault=r.vault AND child.source=r.source AND child.parent=r.revision
         LEFT JOIN preferences profile ON profile.assertion=a.id
         LEFT JOIN entity_subjects e ON e.assertion=a.id
         LEFT JOIN causal_edges link ON link.proof=a.id
         LEFT JOIN assertions cause ON cause.id=link.cause AND cause.vault=a.vault
              AND cause.source=a.source AND cause.revision=a.revision
         LEFT JOIN assertions effect ON effect.id=link.effect AND effect.vault=a.vault
              AND effect.source=a.source AND effect.revision=a.revision
         WHERE a.vault=?2 AND m.head IS NOT NULL AND (?3 IS NULL OR m.project_id=?3)
           AND r.recorded_at<=?4 AND (child.recorded_at IS NULL OR ?4<child.recorded_at)
           AND (r.valid_from IS NULL OR r.valid_from<=?7)
           AND (r.valid_until IS NULL OR ?7<r.valid_until)
         ORDER BY a.id IN (SELECT rowid FROM assertion_terms WHERE assertion_terms MATCH ?5) DESC,
                  r.recorded_at DESC,a.id DESC LIMIT ?6")?;
    let mut rows = statement.query(params![
        encoder,
        vault.0,
        query.project_id,
        query.known_at,
        expression,
        WINDOW + 1,
        query.valid_at
    ])?;
    let mut mentions = db.prepare("SELECT name FROM mentions WHERE assertion=?")?;
    let mut candidates = Vec::new();
    let mut names = Vec::new();
    let mut authors = Vec::new();
    let mut subjects = Vec::new();
    let mut supports = BTreeMap::new();
    let mut observations = comparisons::Snapshot::default();
    let mut seeds = BTreeMap::<String, BTreeSet<usize>>::new();
    let mut partial = terms.len() > 48;
    while let Some(row) = rows.next()? {
        if candidates.len() == WINDOW {
            partial = true;
            break;
        }
        let id: i64 = row.get(0)?;
        let source = Source {
            source_id: row.get(1)?,
            revision: row.get(2)?,
        };
        let proof = evidence(db, vault, &source)?;
        let start: usize = row.get(3)?;
        let end: usize = row.get(4)?;
        let quote = proof.text.get(start..end).ok_or(Error::Storage)?;
        if !proof.verifies(start..end, quote) {
            return Err(Error::Storage);
        }
        // A single visibility check covers all three assertion spans. Both
        // endpoints are foreign keys constrained to the proof's exact revision.
        let fact_id = |lo: usize, hi: usize| format!("{}:{lo}:{hi}", source.revision);
        let causal_link = match (
            row.get::<_, Option<usize>>(17)?,
            row.get::<_, Option<usize>>(19)?,
        ) {
            (Some(a), Some(b)) => Some(crate::CausalLink {
                cause_id: fact_id(a, row.get(18)?),
                effect_id: fact_id(b, row.get(20)?),
            }),
            (None, None) => None,
            _ => return Err(Error::Storage),
        };
        indices.insert(id, candidates.len());
        if let Some(q) = edges.as_mut() {
            let mut rows = q.query(params![id, vault.0, source.source_id, source.revision])?;
            if let Some(edge) = rows.next()? {
                let proof_start: usize = edge.get(2)?;
                let proof_end: usize = edge.get(3)?;
                let witness = proof
                    .text
                    .get(proof_start..proof_end)
                    .ok_or(Error::Storage)?;
                if !proof.verifies(proof_start..proof_end, witness) {
                    return Err(Error::Storage);
                }
                pending.push(citations::Edge {
                    subject: id,
                    target: edge.get(0)?,
                    kind: serde_json::from_value(serde_json::Value::String(edge.get(1)?))
                        .map_err(|_| Error::Storage)?,
                    proof: witness.to_owned(),
                });
            }
        }
        let fact = Fact {
            causal_link,
            id: fact_id(start, end),
            vault_id: vault.clone(),
            kind: serde_json::from_str(&row.get::<_, String>(5)?).map_err(|_| Error::Storage)?,
            value: quote.to_owned(),
            status: serde_json::from_str(&row.get::<_, String>(6)?).map_err(|_| Error::Storage)?,
            by: proof.speaker.label().to_string(),
            sources: vec![source],
            alias_evidence: None,
            citation: None,
            contributor_ref: Some(row.get(21)?),
            preference: None,
            project_id: row.get(8)?,
            conflict_group: row.get(7)?,
            time: Timeline {
                recorded_at: proof.recorded_at,
                recorded_until: row.get(9)?,
                valid_from: row.get(11)?,
                valid_until: row.get(12)?,
            },
        };

        subjects.push(match row.get::<_, Option<String>>(14)? {
            Some(kind) => Some(entities::Subject {
                kind,
                name: row.get(15)?,
                alias: row.get(16)?,
            }),
            None => None,
        });
        if let Some(slot) = row.get::<_, Option<String>>(22)? {
            observations.include(&fact, slot, row.get(23)?, row.get(24)?, row.get(25)?);
        } else if let Some(signature) = row.get::<_, Option<Vec<u8>>>(13)? {
            supports.insert(fact.id.clone(), (proof.contributor.clone(), signature));
        }
        authors.push(proof.contributor);
        let entities = mentions
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if matcher.score(quote).is_some() {
            for name in &entities {
                seeds
                    .entry(name.clone())
                    .or_default()
                    .insert(candidates.len());
            }
        }
        names.push(entities);
        let vector = row.get::<_, Option<Vec<u8>>>(10)?.map(decode).transpose()?;
        candidates.push(Candidate {
            fact,
            vector,
            graph: 0,
        });
    }
    // A repeated surface mention is weak ranking context, never a way
    // around missing or ambiguous identity evidence on a name lookup.
    let single_name = entities::name_lookup(&query.query);
    for index in 0..candidates.len() {
        let row = &candidates[index];
        let count = names[index]
            .iter()
            .filter_map(|name| seeds.get(name))
            .flatten()
            .filter(|&&other| {
                other != index
                    && authors[other] == authors[index]
                    && candidates[other].fact.project_id == row.fact.project_id
                    && candidates[other].fact.by == row.fact.by
            })
            .collect::<BTreeSet<_>>()
            .len();
        candidates[index].graph = if single_name { count.min(1) } else { count };
    }
    if !partial && single_name {
        entities::resolve(&query.query, &subjects, &authors, &mut candidates);
    }
    if !partial && matcher.allows_expansion() {
        citations::attach(&mut candidates, &indices, pending, &matcher);
    }
    let facts = rank_window(&query.query, vector, candidates, !partial);
    // Consolidate identical, independently evidenced preferences within the
    // same authorized project and speaker. Corrections/erasure remove support
    // automatically because contributors are selected from this snapshot.
    let mut profile = BTreeMap::new();
    let mut consolidated: Vec<Fact> = Vec::new();
    for mut fact in facts {
        if !partial && !observations.attach(&mut fact) {
            continue;
        }
        if let Some((actor, signature)) = supports.remove(&fact.id) {
            let key = (
                fact.project_id.clone(),
                actor,
                fact.by.clone(),
                signature,
                fact.time.valid_from,
                fact.time.valid_until,
            );
            let i = *profile.entry(key).or_insert(consolidated.len());
            if let Some(prior) = consolidated.get_mut(i) {
                prior.sources.extend(fact.sources);
                continue;
            }
        }
        consolidated.push(fact);
    }
    partial |= consolidated.len() > limit;
    consolidated.truncate(limit);
    Ok(Page {
        facts: consolidated,
        partial,
    })
}
