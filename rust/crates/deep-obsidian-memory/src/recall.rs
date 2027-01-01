use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Duration;

use futures_util::{stream, StreamExt};
use serde::Serialize;

use crate::{Fact, FactProvider, NoteRef, Page, Query, VaultId};

const PER_VAULT: usize = 16;
const MAX_IN_FLIGHT: usize = 4;
const DEADLINE: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
#[error("access denied")]
pub struct Denied;

/// Server-side intersection of the current principal, intended audience and
/// verified vault incarnations. Reject inconsistent grants across aliases.
pub trait Access: Sync {
    fn readable(&self) -> Result<Vec<VaultId>, Denied>;
}

/// Only live, previously validated metadata. Never perform discovery or IO on notes.
pub trait Links: Sync {
    fn pointer(&self, fact: &Fact) -> Option<NoteRef>;
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecallError {
    #[error("access denied")]
    Denied,
    #[error("fact retrieval unavailable")]
    Unavailable,
    #[error("insufficient budget")]
    InsufficientBudget,
    #[error("invalid query")]
    InvalidQuery,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    #[serde(flatten)]
    pub fact: Fact,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub note_refs: Vec<NoteRef>,
}

#[derive(Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Recall {
    pub facts: Vec<Hit>,
    pub partial: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub insufficient_budget: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub incomplete: Vec<VaultId>,
}

fn authorized(
    policy: &impl Access,
    scope: Option<&[VaultId]>,
) -> Result<BTreeSet<VaultId>, RecallError> {
    let readable: BTreeSet<_> = policy
        .readable()
        .map_err(|_| RecallError::Denied)?
        .into_iter()
        .collect();
    if readable.iter().any(|id| id.0.is_empty()) {
        return Err(RecallError::Denied);
    }
    match scope {
        None => Ok(readable),
        Some(ids) if !ids.is_empty() && ids.iter().all(|id| readable.contains(id)) => {
            Ok(ids.iter().cloned().collect())
        }
        Some(_) => Err(RecallError::Denied),
    }
}

fn within(t: i64, start: Option<i64>, end: Option<i64>) -> bool {
    start.is_none_or(|s| t >= s) && end.is_none_or(|e| t < e)
}

impl Fact {
    pub(crate) fn matches_query(&self, query: &Query) -> bool {
        let visible = |time: &crate::Timeline| {
            within(query.known_at, Some(time.recorded_at), time.recorded_until)
                && within(query.valid_at, time.valid_from, time.valid_until)
        };
        let comparison = self.preference.as_ref().is_none_or(|p| {
            self.by == "user"
                && self.kind == crate::Kind::Preference
                && self.status == crate::Status::Confirmed
                && self
                    .contributor_ref
                    .as_ref()
                    .is_some_and(|s| !s.trim().is_empty())
                && !p.id.trim().is_empty()
                && !p.context.is_empty()
                && p.evidence.iter().any(|e| {
                    self.sources.contains(&e.source) && e.value == self.value && e.time == self.time
                })
                && p.evidence.iter().all(|e| {
                    visible(&e.time)
                        && !e.source.source_id.is_empty()
                        && !e.source.revision.is_empty()
                        && !e.preferred.is_empty()
                        && !e.alternative.is_empty()
                        && e.preferred != e.alternative
                        && !e.value.trim().is_empty()
                })
        });
        let citation = self.citation.as_ref().is_none_or(|link| {
            let other = &link.target;
            self.vault_id == other.vault_id
                && self.project_id == other.project_id
                && other.citation.is_none()
                && other.matches_query(query)
                && self.by == "user"
                && other.by == "user"
                && !link.proof.trim().is_empty()
                && self.sources.len() == 1
                && other.sources.len() == 1
                && self.sources[0].source_id != other.sources[0].source_id
                && !other.sources[0].source_id.is_empty()
                && !other.sources[0].revision.is_empty()
                && !other.value.trim().is_empty()
                && !other.id.trim().is_empty()
        });
        comparison
            && citation
            && visible(&self.time)
            && self
                .alias_evidence
                .as_ref()
                .is_none_or(|e| visible(&e.time))
            && (query.project_id.is_none() || query.project_id == self.project_id)
    }
}

// Treat a mismatched namespace as a failed profile, including its diagnostics.
fn validate(vault: &VaultId, query: &Query, page: Page) -> Option<Vec<Fact>> {
    if page.facts.len() > PER_VAULT {
        return None;
    }
    let mut ids = BTreeMap::new();
    let mut facts = vec![];
    for mut fact in page.facts {
        if fact.vault_id != *vault
            || fact.id.trim().is_empty()
            || fact
                .conflict_group
                .as_ref()
                .is_some_and(|group| group.trim().is_empty())
            || fact.alias_evidence.as_ref().is_some_and(|e| {
                e.by != fact.by
                    || e.value.trim().is_empty()
                    || e.source.source_id.is_empty()
                    || e.source.revision.is_empty()
            })
            || fact.sources.is_empty()
            || fact.by.trim().is_empty()
            || fact.value.trim().is_empty()
            || fact
                .sources
                .iter()
                .any(|s| s.source_id.is_empty() || s.revision.is_empty())
        {
            return None;
        }
        // Never present one alternative as settled when the rest of the
        // conflict may have been lost to the provider's window.
        if page.partial && fact.conflict_group.is_some() {
            continue;
        }
        if !fact.matches_query(query) {
            continue;
        }
        let mut sources = HashSet::new();
        fact.sources
            .retain(|source| sources.insert((source.source_id.clone(), source.revision.clone())));
        if let Some(&index) = ids.get(&fact.id) {
            if facts[index] != fact {
                return None;
            }
        } else {
            ids.insert(fact.id.clone(), facts.len());
            facts.push(fact);
        }
    }
    Some(facts)
}

// Common lexical evidence breaks ties between unrelated provider score scales.
// Keep the provider order inside each profile. Never consult link availability.
fn rank(query: &Query, pages: Vec<Vec<Fact>>) -> Vec<Vec<Fact>> {
    let words = |s: &str| {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect::<HashSet<_>>()
    };
    let terms = words(&query.query);
    let mut queues: Vec<_> = pages
        .into_iter()
        .map(|facts| {
            facts
                .into_iter()
                .map(|f| {
                    let score = terms.intersection(&words(&f.value)).count();
                    (score, f)
                })
                .collect::<std::collections::VecDeque<_>>()
        })
        .collect();
    let mut groups: Vec<Vec<Fact>> = vec![];
    let mut conflicts = BTreeMap::new();
    while let Some(queue) = queues
        .iter_mut()
        .filter(|q| !q.is_empty())
        .max_by_key(|q| q[0].0)
    {
        let (_, fact) = queue.pop_front().unwrap();
        let index = match &fact.conflict_group {
            Some(group) => *conflicts
                .entry((
                    fact.vault_id.clone(),
                    fact.project_id.clone(),
                    group.clone(),
                ))
                .or_insert(groups.len()),
            None => groups.len(),
        };
        if index == groups.len() {
            groups.push(vec![]);
        }
        groups[index].push(fact);
    }
    groups
}

impl Recall {
    // Conservative upper bound for byte-level tokenizers, including JSON escaping.
    pub fn wire_bytes(&self) -> usize {
        serde_json::to_vec(self)
            .expect("serializable fact response")
            .len()
    }
}

fn pack(
    mut response: Recall,
    groups: Vec<Vec<Fact>>,
    links: Option<&dyn Links>,
    budget: usize,
) -> Result<Recall, RecallError> {
    if response.wire_bytes() > budget {
        response.incomplete.clear();
        if response.wire_bytes() > budget {
            return Err(RecallError::InsufficientBudget);
        }
    }
    for group in groups {
        let before = response.facts.len();
        response.facts.extend(group.into_iter().map(|fact| Hit {
            fact,
            note_refs: vec![],
        }));
        if response.wire_bytes() > budget {
            response.facts.truncate(before);
            response.insufficient_budget = true;
            if response.wire_bytes() > budget {
                return Err(RecallError::InsufficientBudget);
            }
            break;
        }
    }
    if let Some(links) = links {
        for index in 0..response.facts.len() {
            let hit = &mut response.facts[index];
            if let Some(link) = links.pointer(&hit.fact) {
                if link.vault_id != hit.fact.vault_id
                    || link.handle.is_empty()
                    || link.path.is_empty()
                    || link.revision.is_empty()
                {
                    continue;
                }
                hit.note_refs.push(link);
                if response.wire_bytes() > budget {
                    response.facts[index].note_refs.clear();
                }
            }
        }
    }
    Ok(response)
}

/// The caller supplies both cutoffs, resolved once for the entire query.
/// Fail closed on a permission change, including during provider and link IO.
pub async fn recall(
    provider: &impl FactProvider,
    policy: &impl Access,
    links: Option<&dyn Links>,
    query: &Query,
    scope: Option<&[VaultId]>,
    max_tokens: usize,
) -> Result<Recall, RecallError> {
    if query.query.trim().is_empty()
        || query
            .project_id
            .as_ref()
            .is_some_and(|p| p.trim().is_empty())
    {
        return Err(RecallError::InvalidQuery);
    }
    let vaults = authorized(policy, scope)?;
    let deadline = tokio::time::Instant::now() + DEADLINE;
    let mut calls = stream::iter(vaults.iter().cloned())
        .map(|vault| async move {
            if !policy.readable()?.contains(&vault) {
                return Err(Denied);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok((vault, None));
            }
            let result =
                tokio::time::timeout_at(deadline, provider.recall(&vault, query, PER_VAULT)).await;
            Ok((vault, result.ok().and_then(Result::ok)))
        })
        .buffer_unordered(MAX_IN_FLIGHT);
    let mut response = Recall::default();
    let mut pages = BTreeMap::new();
    while let Some(result) = calls.next().await {
        let (vault, page) = result.map_err(|_: Denied| RecallError::Denied)?;
        let partial = page.as_ref().is_none_or(|p| p.partial);
        let facts = page.and_then(|p| validate(&vault, query, p));
        if partial || facts.is_none() {
            response.partial = true;
            response.incomplete.push(vault.clone());
        }
        if let Some(facts) = facts {
            pages.insert(vault, facts);
        }
    }
    if authorized(policy, scope)? != vaults {
        return Err(RecallError::Denied);
    }
    if pages.is_empty() && !vaults.is_empty() {
        return Err(RecallError::Unavailable);
    }
    response.incomplete.sort();
    let result = pack(
        response,
        rank(query, pages.into_values().collect()),
        links,
        max_tokens,
    )?;
    if authorized(policy, scope)? != vaults {
        return Err(RecallError::Denied);
    }
    Ok(result)
}
