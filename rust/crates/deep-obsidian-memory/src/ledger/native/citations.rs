//! One hop over two authorized, receipt-verified facts. Unsupported edges
//! add neither metadata nor a vote. Never follow a handle into another page.
use crate::{fusion::Candidate, matcher::Matcher, Citation, Fact, Kind, Relation, Status};
use std::collections::BTreeMap;

pub(super) struct Edge {
    pub subject: i64,
    pub target: i64,
    pub kind: Relation,
    pub proof: String,
}

fn supported(subject: &Fact, target: &Fact, kind: Relation) -> bool {
    if subject.vault_id != target.vault_id
        || subject.project_id != target.project_id
        || subject.sources.len() != 1
        || target.sources.len() != 1
        || subject.sources[0].source_id == target.sources[0].source_id
        || subject.by != "user"
        || target.by != "user"
        || subject.status != Status::Confirmed
        || subject.time.recorded_at < target.time.recorded_at
    {
        return false;
    }
    match kind {
        Relation::RefersTo => {
            subject.kind == Kind::Decision
                && target.kind == Kind::Decision
                && matches!(target.status, Status::Confirmed | Status::Proposed)
        }
        Relation::CausedBy | Relation::After | Relation::Before => {
            subject.kind == Kind::Observation
                && target.kind == Kind::Observation
                && target.status == Status::Confirmed
        }
    }
}

pub(super) fn attach(
    rows: &mut [Candidate],
    index: &BTreeMap<i64, usize>,
    edges: Vec<Edge>,
    matcher: &Matcher,
) {
    // Snapshot the targets before applying even the first edge. Never
    // recursively include a third contributor or amplify an inferred chain.
    let mut verified = vec![];
    for edge in edges {
        let (Some(&i), Some(&j)) = (index.get(&edge.subject), index.get(&edge.target)) else {
            continue;
        };
        let child = &rows[i].fact;
        let parent = &rows[j].fact;
        if !supported(child, parent, edge.kind) {
            continue;
        }
        let mut target = parent.clone();
        target.citation = None;
        verified.push((
            i,
            Citation {
                kind: edge.kind,
                proof: edge.proof,
                target: Box::new(target),
            },
        ));
    }
    for (i, link) in verified {
        if matcher.score(&link.target.value).is_some() {
            // A cited assertion has two independently checked receipts.
            // Admit one hop even without a shared token in the dependent fact.
            rows[i].graph = rows[i].graph.max(2);
        }
        rows[i].fact.citation = Some(link);
    }
}
