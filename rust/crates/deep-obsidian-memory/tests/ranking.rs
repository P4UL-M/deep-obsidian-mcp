//! Compare a fixed authorized flat corpus to independent per-profile results.
//! Both arms receive the same lexical provider, distractors and wire limit.
use async_trait::async_trait;
use deep_obsidian_memory::*;
use std::collections::BTreeSet;

// A tiny frozen bilingual vocabulary stands in for a common local scorer.
// Only terms and values are visible. No answer key, profile IDs or links.
fn overlap(question: &str, value: &str) -> usize {
    let terms = |s: &str| {
        s.split_whitespace()
            .map(|w| match w.to_lowercase().as_str() {
                "release" => "déploiement".to_owned(),
                "approver" => "valide".to_owned(),
                _ => w.to_lowercase(),
            })
            .collect::<BTreeSet<_>>()
    };
    terms(question).intersection(&terms(value)).count()
}

struct Corpus {
    flat: bool,
    rows: Vec<Fact>,
}

impl Access for Corpus {
    fn readable(&self) -> Result<Vec<VaultId>, Denied> {
        let ids = if self.flat {
            vec!["all"]
        } else {
            vec!["aaa", "bbb", "ccc", "ccc"]
        };
        Ok(ids.into_iter().map(|s| VaultId(s.into())).collect())
    }
}

#[async_trait]
impl FactProvider for Corpus {
    async fn recall(&self, id: &VaultId, query: &Query, limit: usize) -> Result<Page, Unavailable> {
        assert_ne!(id.0, "unauthorized");
        let mut hits = vec![];
        for fact in &self.rows {
            if fact.vault_id.0 == "unauthorized" || (!self.flat && fact.vault_id != *id) {
                continue;
            }
            let mut item = fact.clone();
            item.vault_id = id.clone();
            hits.push((overlap(&query.query, &item.value), item));
        }
        hits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        Ok(Page {
            partial: hits.len() > limit,
            facts: hits.into_iter().take(limit).map(|(_, fact)| fact).collect(),
        })
    }
}

#[tokio::test]
async fn report_the_cross_language_gap_in_the_lexical_merge() {
    let mut corpus = Corpus {
        flat: true,
        rows: vec![
            row("aaa", "owner", "The release approver is Dana"),
            row("bbb", "audit", "Audit du déploiement"),
            row("ccc", "stale", "Procédure de déploiement"),
        ],
    };
    let question = "qui valide le déploiement";
    for budget in [256, 1024, 2048] {
        corpus.flat = true;
        let baseline = metrics(&corpus, question, "owner", budget).await;
        assert_eq!(baseline, [1.0; 3]);
        corpus.flat = false;
        let scores = measure(&corpus, question, "owner", budget, false).await;
        let paired = metrics(&corpus, question, "owner", budget).await;
        assert_eq!(paired, baseline);
        eprintln!("translation budget={budget} [MRR, nDCG@5, recall] flat={baseline:?} lexical={scores:?} common={paired:?}");
        // The large-budget exhaustive view must retain the witness. Report
        // its position independently so a ranking improvement can pass too.
        if budget >= 1024 {
            assert_eq!(scores[2], 1.);
        }
    }
}

fn row(vault: &str, id: &str, value: &str) -> Fact {
    Fact {
        id: id.into(),
        vault_id: VaultId(vault.into()),
        kind: Kind::Decision,
        status: Status::Confirmed,
        value: value.into(),
        by: "lead".into(),
        sources: vec![Source {
            source_id: id.into(),
            revision: "1".into(),
        }],
        project_id: None,
        conflict_group: None,
        time: Timeline::default(),
    }
}

// One relevant answer per question. If the answer is absent, all metrics are zero.
async fn metrics(corpus: &Corpus, question: &str, target: &str, budget: usize) -> [f64; 3] {
    measure(corpus, question, target, budget, true).await
}

async fn measure(
    corpus: &Corpus,
    question: &str,
    target: &str,
    budget: usize,
    common: bool,
) -> [f64; 3] {
    let query = Query {
        query: question.into(),
        project_id: None,
        valid_at: 10,
        known_at: 10,
    };
    let answer = if common {
        recall_scored(corpus, corpus, None, &query, None, budget, |text| {
            overlap(question, text)
        })
        .await
    } else {
        recall(corpus, corpus, None, &query, None, budget).await
    }
    .unwrap();
    assert!(answer.wire_bytes() <= budget);
    assert!(!serde_json::to_string(&answer)
        .unwrap()
        .contains("unauthorized"));
    let Some(index) = answer.facts.iter().position(|hit| hit.fact.id == target) else {
        return [0.0; 3];
    };
    let rank = (index + 1) as f64;
    [
        1. / rank,
        if index < 5 {
            1. / (rank + 1.).log2()
        } else {
            0.
        },
        1.,
    ]
}

#[tokio::test]
async fn compare_bilingual_profile_merge_with_single_corpus() {
    let cases = [
        ("date migration atlas", "a", "Date migration atlas lundi"),
        (
            "release schedule beacon",
            "b",
            "Release schedule beacon Wednesday",
        ),
        (
            "procédure secours atlas",
            "c",
            "Procédure secours atlas validée",
        ),
        ("archive owner beacon", "d", "Archive owner beacon assigned"),
    ];
    for scale in [1, 10, 100] {
        let mut rows = vec![
            row("aaa", "a", cases[0].2),
            row("aaa", "b", cases[1].2),
            row("bbb", "c", cases[2].2),
            row("ccc", "d", cases[3].2),
        ];
        for i in 0..scale {
            rows.push(row("ccc", &format!("z{i}"), "atlas beacon"));
        }
        for (question, _, _) in cases {
            rows.push(row("unauthorized", "unauthorized", question));
        }
        let mut corpus = Corpus { flat: false, rows };
        for budget in [256, 1024, 2048] {
            let mut totals = [[0.; 3]; 2];
            for (question, target, _) in cases {
                for (i, total) in totals.iter_mut().enumerate() {
                    corpus.flat = i == 0;
                    let scores = metrics(&corpus, question, target, budget).await;
                    for (sum, score) in total.iter_mut().zip(scores) {
                        *sum += score / cases.len() as f64;
                    }
                }
            }
            eprintln!("distractors={scale} budget={budget} [MRR, nDCG@5, recall] flat={:?} federated={:?}",totals[0],totals[1]);
            assert_eq!(totals[0], totals[1]);
            if budget >= 1024 {
                assert_eq!(totals[1], [1.; 3]);
            }
        }
    }
}
