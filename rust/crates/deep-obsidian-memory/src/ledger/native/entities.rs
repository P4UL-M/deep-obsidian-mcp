//! Conservative one-hop retrieval over explicit, cited names. No global
//! identity, name-based person merge or inference from adjacent events.
use super::{Claim, Connection, Result};
use crate::{fusion::Candidate, AliasEvidence, Kind, Status};
use rusqlite::params;

pub(super) struct Subject {
    pub kind: String,
    pub name: String,
    pub alias: Option<String>,
}

fn proper(name: &str) -> bool {
    (3..=48).contains(&name.len())
        && name.starts_with(char::is_uppercase)
        && name.chars().all(char::is_alphabetic)
}

// Only publish a typed subject inside a model-selected assertion. Require
// literal model mentions as well as an unambiguous sentence construction.
fn subject(claim: &Claim, quote: &str) -> Option<Subject> {
    if claim.status != Status::Confirmed
        || !matches!(claim.kind, Kind::Decision | Kind::Observation)
    {
        return None;
    }
    let body = quote.strip_suffix('.').unwrap_or(quote);
    let (label, rest) = body.strip_prefix("Le ").unwrap_or(body).split_once(' ')?;
    let kind = match label.to_lowercase().as_str() {
        "project" | "projet" => "project",
        "robot" => "robot",
        _ => return None,
    };
    let (name, predicate) = rest.split_once(' ')?;
    let mentioned = |word: &str| proper(word) && claim.entities.iter().any(|e| e == word);
    if !mentioned(name) {
        return None;
    }
    let alias = [
        "is also known as ",
        "est aussi appelé ",
        "est également appelé ",
    ]
    .into_iter()
    .find_map(|prefix| predicate.strip_prefix(prefix));
    if let Some(other) = alias {
        if !mentioned(other) || other == name || claim.kind != Kind::Observation {
            return None;
        }
    } else {
        // Decline compound names and incidental mentions. Keep the predicate
        // narrow so a malformed declaration cannot become a target.
        let (verb, _) = predicate.split_once(' ')?;
        if !matches!(
            verb,
            "starts"
                | "opens"
                | "launches"
                | "démarre"
                | "ouvre"
                | "commence"
                | "mesure"
                | "measures"
        ) {
            return None;
        }
    }
    Some(Subject {
        kind: kind.into(),
        name: name.into(),
        alias: alias.map(str::to_owned),
    })
}

pub(super) fn index(db: &Connection, id: i64, claim: &Claim, quote: &str) -> Result<()> {
    if let Some(s) = subject(claim, quote) {
        db.execute(
            "INSERT INTO entity_subjects(assertion,kind,name,alias) VALUES(?,?,?,?)",
            params![id, s.kind, s.name, s.alias],
        )?;
    }
    Ok(())
}

pub(super) fn name_lookup(query: &str) -> bool {
    proper(query.trim())
}

// The caller supplies one complete, authorized bitemporal snapshot. A
// declaration must be unique at both ends. Never chain names or bridge
// contributors, speakers, projects, kinds or profiles.
pub(super) fn resolve(
    query: &str,
    subjects: &[Option<Subject>],
    authors: &[String],
    rows: &mut [Candidate],
) {
    let query = query.trim();

    let unique = |endpoint: &str| {
        let mut matches = subjects.iter().enumerate().filter_map(|(i, subject)| {
            let s = subject.as_ref()?;
            let alias = s.alias.as_deref()?;
            (s.name == endpoint || alias == endpoint).then_some((i, s, alias))
        });
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    };
    let Some((index, declaration, alias)) = unique(query) else {
        return;
    };
    let target = if query == alias {
        declaration.name.as_str()
    } else {
        alias
    };
    if unique(target).is_none() {
        return;
    }
    let proof = &rows[index].fact;
    let evidence = AliasEvidence {
        source: proof.sources[0].clone(),
        value: proof.value.clone(),
        by: proof.by.clone(),
        time: proof.time.clone(),
    };
    let project = proof.project_id.clone();
    for (i, (subject, row)) in subjects.iter().zip(rows).enumerate() {
        let Some(s) = subject else { continue };
        if s.alias.is_none()
            && s.kind == declaration.kind
            && s.name == target
            && authors[i] == authors[index]
            && row.fact.project_id == project
            && row.fact.by == evidence.by
        {
            row.fact.alias_evidence = Some(evidence.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearby_events_proposals_and_partial_model_mentions_do_not_bind_names() {
        let quote = "Project Atlas is also known as Orage.";
        let mut claim = Claim {
            span: 0..quote.len(),
            causal: None,
            comparison: None,
            citation: None,
            kind: Kind::Observation,
            status: Status::Confirmed,
            group: None,
            entities: vec!["Atlas".into(), "Orage".into()],
        };
        for text in [
            "Project Atlas stopped before Orage started.",
            "Project Atlas is not also known as Orage.",
            "Project Atlas is also known as Orage today.",
            "Project Atlas is also known as Orage?",
            "Project Atlas is also known as Atlas.",
            "Alice Atlas is also known as Orage.",
            "Project Atlas is also known as OrageSud.",
        ] {
            assert!(subject(&claim, text).is_none());
        }
        assert!(subject(&claim, quote).is_some());
        claim.status = Status::Proposed;
        assert!(subject(&claim, quote).is_none());
        claim.status = Status::Confirmed;
        claim.entities.pop();
        assert!(subject(&claim, quote).is_none());
    }
}
