//! Merge evidence for one authorized, time-filtered candidate set. The caller
//! computes embeddings and graph adjacency. Ranking only sees local data.
use crate::{matcher::Matcher, Fact, Kind, Status};

pub(crate) struct Candidate {
    pub fact: Fact,
    pub vector: Option<Vec<f32>>,
    /// Distinct direct hits that share an entity with this fact in this vault.
    pub graph: usize,
}

struct Evidence {
    fact: Fact,
    lexical: Option<usize>,
    semantic: Option<f64>,
    graph: usize,
    score: f64,
}

// Accumulate in f64 so large finite f32 inputs do not overflow the norms.
// Absent, malformed and zero-length signals cast no vote.
fn cosine(left: &[f32], right: &[f32]) -> Option<f64> {
    if left.len() != right.len() {
        return None;
    }
    let (mut dot, mut a, mut b) = (0., 0., 0.);
    for (&x, &y) in left.iter().zip(right) {
        let (x, y) = (f64::from(x), f64::from(y));
        dot += x * y;
        a += x * x;
        b += y * y;
    }
    let similarity = dot / (a * b).sqrt();
    similarity.is_finite().then(|| similarity.clamp(-1., 1.))
}

// Weighted reciprocal rank fusion. A tie occupies one rank, independently
// of candidate order. A small offset fits short candidate lists.
fn vote<K: Ord>(
    rows: &mut [Evidence],
    signal: impl Fn(&Evidence) -> Option<K>,
    weight: impl Fn(&Evidence) -> f64,
) {
    let mut list: Vec<_> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, row)| signal(row).map(|key| (key, i)))
        .collect();
    list.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let mut rank = 1;
    for (offset, (key, index)) in list.iter().enumerate() {
        if offset > 0 && list[offset - 1].0 != *key {
            rank = offset + 1;
        }
        let row = &mut rows[*index];
        row.score += weight(row) / (8 + rank) as f64;
    }
}

// Within one authorized profile, allow one weaker paraphrase only when
// it clearly separates from the runner-up. Count weak and tied competitors
// before admission. Sparse snapshots and truncated scans keep the strict floor.
const DIRECT: f64 = 0.5;
fn vector_floor(scores: &[Option<f64>]) -> f64 {
    let mut best = f64::NEG_INFINITY;
    let mut second = best;
    if scores.len() < 3 || scores.iter().any(Option::is_none) {
        return DIRECT;
    }
    for &score in scores.iter().flatten() {
        if score > best {
            second = best;
            best = score;
        } else if score > second {
            second = score;
        }
    }
    if best >= 0.40 && best - second >= 0.12 {
        best.min(DIRECT)
    } else {
        DIRECT
    }
}

#[cfg(test)]
fn rank(query: &str, vector: Option<&[f32]>, rows: Vec<Candidate>) -> Vec<Fact> {
    rank_window(query, vector, rows, true)
}

pub(crate) fn rank_window(
    query: &str,
    vector: Option<&[f32]>,
    rows: Vec<Candidate>,
    complete: bool,
) -> Vec<Fact> {
    let matcher = Matcher::new(query);
    let mut eligible = vec![];
    let scores: Vec<_> = rows
        .iter()
        .map(|candidate| {
            vector
                .zip(candidate.vector.as_deref())
                .and_then(|(q, v)| cosine(q, v))
        })
        .collect();
    let floor = if complete {
        vector_floor(&scores)
    } else {
        DIRECT
    };
    for (candidate, similarity) in rows.into_iter().zip(scores) {
        let lexical = matcher.score(&candidate.fact.value);
        if lexical.is_none() && !matcher.allows_expansion() {
            continue;
        }
        let semantic = similarity.filter(|s| *s >= floor);
        if lexical.is_none()
            && semantic.is_none()
            && candidate.graph < 2
            && candidate.fact.alias_evidence.is_none()
        {
            continue;
        }
        eligible.push(Evidence {
            fact: candidate.fact,
            lexical,
            semantic,
            graph: candidate.graph.min(4),
            score: 0.,
        });
    }

    // A verified, explicit alternate name supplies one lexical-equivalent
    // vote. It never feeds another round of expansion.
    vote(
        &mut eligible,
        |e| e.fact.alias_evidence.as_ref().map(|_| 1),
        |_| 1.,
    );
    // Keep remote scales, note pointers and wall time out of the computation.
    // Positive finite cosine bits sort in numeric order. A borderline vector
    // should contribute less than a near-exact paraphrase even at rank one.
    vote(&mut eligible, |e| e.lexical, |_| 1.);
    vote(
        &mut eligible,
        |e| e.semantic.map(f64::to_bits),
        |e| 1.2 * e.semantic.unwrap_or_default(),
    );
    vote(
        &mut eligible,
        |e| (e.graph > 0).then_some(e.graph),
        |e| 0.07 * e.graph as f64,
    );
    vote(
        &mut eligible,
        |e| {
            Some((
                e.fact.time.valid_from.unwrap_or(e.fact.time.recorded_at),
                e.fact.time.recorded_at,
            ))
        },
        |_| 0.08,
    );

    let preference = matcher
        .terms()
        .iter()
        .any(|t| t.starts_with("pref") || t.starts_with("favori") || t.starts_with("favourit"));
    for row in &mut eligible {
        // Weak priors only. Do not remove historical or conflicting claims.
        row.score *= match row.fact.status {
            Status::Confirmed => 1.0,
            Status::Disputed => 0.98,
            Status::Proposed => 0.94,
            Status::Retracted => 0.88,
        };
        if preference && row.fact.kind == Kind::Preference {
            row.score *= 1.07;
        }
    }
    eligible.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.fact.vault_id.cmp(&b.fact.vault_id))
            .then_with(|| a.fact.id.cmp(&b.fact.id))
    });
    eligible.into_iter().map(|e| e.fact).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Source, Timeline, VaultId};

    fn row(id: &str, value: &str) -> Candidate {
        Candidate {
            fact: Fact {
                id: id.into(),
                vault_id: VaultId("synthetic".into()),
                kind: Kind::Observation,
                value: value.into(),
                status: Status::Confirmed,
                by: "operator".into(),
                causal_link: None,
                alias_evidence: None,
                citation: None,
                contributor_ref: None,
                preference: None,
                sources: vec![Source {
                    source_id: id.into(),
                    revision: "r1".into(),
                }],
                project_id: None,
                conflict_group: None,
                time: Timeline::default(),
            },
            vector: None,
            graph: 0,
        }
    }

    fn ids(hits: Vec<Fact>) -> Vec<String> {
        hits.into_iter().map(|f| f.id).collect()
    }

    #[test]
    fn only_a_clear_in_profile_leader_can_cross_the_semantic_floor() {
        for (scores, expected) in [
            (vec![Some(0.44), Some(0.19), Some(0.11)], 0.44),
            (vec![Some(0.44), Some(0.43), Some(0.01)], DIRECT),
            (vec![Some(0.44), Some(0.44), Some(0.01)], DIRECT),
            (vec![Some(0.49), Some(0.22)], DIRECT),
            (vec![Some(0.49), None, Some(0.02)], DIRECT),
            (vec![Some(0.28), Some(0.11), Some(0.02)], DIRECT),
            (vec![Some(0.75), Some(0.62), Some(0.44)], DIRECT),
        ] {
            assert_eq!(vector_floor(&scores), expected);
        }
    }

    #[test]
    fn bounded_semantic_rescue_needs_a_full_snapshot_and_cannot_override_a_code() {
        let cases = || {
            [("a", 0.45f32), ("b", 0.18), ("c", 0.04)]
                .into_iter()
                .map(|(id, similarity)| {
                    let mut candidate = row(id, "unrelated");
                    candidate.vector =
                        Some(vec![similarity, (1. - similarity * similarity).sqrt()]);
                    candidate
                })
                .collect()
        };
        let axis = Some(&[1., 0.][..]);
        assert_eq!(ids(rank_window("orchard", axis, cases(), true)), ["a"]);
        assert!(rank_window("orchard", axis, cases(), false).is_empty());
        assert!(rank_window("PR-42", axis, cases(), true).is_empty());
        assert!(rank_window("de la the", axis, cases(), true).is_empty());
    }

    #[test]
    fn cosine_needs_compatible_finite_nonzero_vectors() {
        for invalid in [
            vec![],
            vec![1.0],
            vec![f32::NAN, 1.0],
            vec![f32::INFINITY, 0.],
            vec![0., 0.],
            vec![-1., 0.],
            vec![0.1, 1.],
        ] {
            let mut item = row("missing", "unrelated");
            item.vector = Some(invalid);
            assert!(rank("orchard", Some(&[1., 0.]), vec![item]).is_empty());
        }
        assert_eq!(cosine(&[f32::MAX, 0.], &[1., 0.]), Some(1.));
        assert_eq!(cosine(&[], &[]), None);
        let mut exact = row("text", "orchard");
        exact.vector = Some(vec![f32::NAN]);
        assert_eq!(ids(rank("orchard", Some(&[1.]), vec![exact])), ["text"]);
    }

    #[test]
    fn indirect_evidence_cannot_bypass_an_identifier_or_empty_question() {
        let mut noise = row("wrong", "PR-421 published");
        noise.vector = Some(vec![1.]);
        noise.graph = usize::MAX;
        assert!(rank("PR-42 published", Some(&[1.]), vec![noise]).is_empty());
        let mut unscoped = row("noise", "miscellaneous");
        unscoped.graph = 3;
        assert!(rank("de la the", None, vec![unscoped]).is_empty());
    }

    #[test]
    fn graph_needs_multiple_neighbors_to_admit_a_related_hit_alone() {
        let mut only_one = row("bad", "an aside");
        only_one.graph = 1;
        let mut neighbor = row("indirect", "another detail");
        neighbor.graph = 9;
        let mut connected = row("connected", "train");
        connected.graph = 2;
        let direct = row("basic", "train");
        let facts = rank("train", None, vec![only_one, neighbor, connected, direct]);
        assert_eq!(ids(facts), ["connected", "basic", "indirect"]);
    }

    #[test]
    fn date_status_and_preference_are_weak_priors_after_visibility_checks() {
        let mut latest = row("current", "format");
        latest.fact.time.valid_from = Some(25);
        let mut first = row("first", "format");
        first.fact.time.valid_from = Some(10);
        let mut preference = row("style", "format");
        preference.fact.kind = Kind::Preference;
        let mut retired = row("old", "format");
        retired.fact.status = Status::Retracted;
        retired.fact.time.recorded_at = 30;
        let result = rank(
            "Preferred format",
            None,
            vec![first, latest, preference, retired],
        );
        assert_eq!(ids(result), ["style", "current", "first", "old"]);
    }

    #[test]
    fn equal_votes_are_stable_across_permuted_vaults() {
        for order in [["b", "a"], ["a", "b"]] {
            let rows = order.map(|name| {
                let mut candidate = row(name, "piano");
                candidate.fact.vault_id = VaultId(name.into());
                candidate.vector = Some(vec![0.5, 0.5]);
                candidate
            });
            assert_eq!(ids(rank("piano", Some(&[1., 1.]), rows.into())), ["a", "b"]);
        }
    }

    #[test]
    fn synthetic_bilingual_top_one_comparison() {
        // Hand-assigned axes simulate bilingual embeddings. This checks fusion
        // mechanics only and says nothing about a particular embedding model.
        let cases = [
            (
                "À quelle heure ferme la terrasse ?",
                "La terrasse ferme à minuit.",
            ),
            (
                "Quel document présenter à la frontière ?",
                "Passport required at the border.",
            ),
            ("Which transport do I use?", "Je me déplace à vélo."),
            (
                "Where does the committee meet?",
                "The committee meets at the station.",
            ),
        ];
        let axis = |i| {
            (0..cases.len())
                .map(|j| if j == i { 1.0 } else { 0.0 })
                .collect::<Vec<_>>()
        };
        let mut lexical = 0;
        let mut fused = 0;
        for (i, (query, expected)) in cases.iter().enumerate() {
            let mut rows: Vec<_> = cases
                .iter()
                .enumerate()
                .map(|(j, (_, value))| {
                    let mut item = row(&j.to_string(), value);
                    item.vector = Some(axis(j));
                    item
                })
                .collect();
            rows.push(row("distractor", "Transport de document confidentiel"));
            let matcher = Matcher::new(query);
            let best = rows
                .iter()
                .filter_map(|row| {
                    matcher
                        .score(&row.fact.value)
                        .map(|score| (score, &row.fact.value))
                })
                .max_by_key(|(score, _)| *score);
            lexical += usize::from(best.is_some_and(|(_, v)| v == expected));
            let ranked = rank(query, Some(&axis(i)), rows);
            fused += usize::from(ranked.first().is_some_and(|f| f.value == *expected));
        }
        println!("synthetic top-1: lexical {lexical}/4, hybrid {fused}/4 (hand-assigned vectors)");
        assert_eq!((lexical, fused), (2, 4));
    }
}
