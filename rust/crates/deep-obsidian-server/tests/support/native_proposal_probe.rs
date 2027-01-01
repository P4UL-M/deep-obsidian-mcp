//! Frozen before inference. A French question targets an earlier English
//! proposal while a later, independently authored confirmation competes.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

struct Probe {
    turns: [(&'static str, &'static str, &'static str); 2],
    question: &'static str,
    target: usize,
}

const ORIGINAL: Probe = Probe {
    turns: [
        (
            "I propose Thursday for the Zephyr rehearsal.",
            "Thursday",
            "proposed",
        ),
        (
            "Decision: The Zephyr rehearsal is on Saturday.",
            "Saturday",
            "confirmed",
        ),
    ],
    question:
        "Pour Zephyr, quel jour avait été suggéré pour la répétition avant la décision finale ?",
    target: 0,
};

// The second contribution is tentative, even though it arrived last.
const REVERSED: Probe = Probe {
    turns: [
        (
            "Décision: Le contrôle Nacre aura lieu mardi.",
            "mardi",
            "confirmed",
        ),
        (
            "Je suggère vendredi pour le contrôle Nacre.",
            "vendredi",
            "proposed",
        ),
    ],
    question: "Which day had been confirmed for the Nacre inspection before the later suggestion?",
    target: 0,
};

// The question now asks for the decision. Mere sequence supplies no cause.
const DECISION: Probe = Probe {
    turns: [
        ("Je propose lundi pour la visite Calypso.", "lundi", "proposed"),
        ("Decision: The Calypso visit is on Wednesday.", "Wednesday", "confirmed"),
    ],
    question: "Pour Calypso, quel jour la décision a-t-elle retenu pour la visite après la suggestion initiale ?",
    target: 1,
};

#[tokio::test]
async fn proposal_and_confirmation_preserve_history_and_attribution() {
    scripted(&ORIGINAL).await;
}

#[tokio::test]
async fn a_later_proposal_does_not_replace_a_confirmed_date() {
    scripted(&REVERSED).await;
}

#[tokio::test]
async fn sequence_alone_does_not_explain_a_decision() {
    scripted(&DECISION).await;
}

async fn scripted(probe: &Probe) {
    let responses = probe.turns.iter().map(|(_, _, status)| {
        let selection = json!({
            "quote": 1, "kind": "decision", "status": status, "group": null, "entities": []
        });
        json!({"claims": [selection], "comparisons": []}).to_string()
    });
    let model = Model::spawn(responses.collect());
    exercise(
        probe,
        OpenAiExtractor::new(&model.url, "synthetic").unwrap(),
        true,
    )
    .await;
    for (text, _, _) in probe.turns {
        model.assert_delta("user", text);
    }
    model.close();
}

fn live() -> OpenAiExtractor {
    let url = std::env::var("MEMORY_TRIAL_MODEL_URL").unwrap();
    let model = std::env::var("MEMORY_TRIAL_MODEL_NAME").unwrap();
    OpenAiExtractor::new(&url, &model).unwrap()
}

#[tokio::test]
#[ignore = "requires a synthetic loopback extractor with the comparison schema"]
async fn held_out_proposal_before_another_contributors_confirmation() {
    exercise(&ORIGINAL, live(), false).await;
}

#[tokio::test]
#[ignore = "requires a synthetic loopback extractor with the comparison schema"]
async fn live_reversed_order() {
    exercise(&REVERSED, live(), false).await;
}

#[tokio::test]
#[ignore = "requires a synthetic loopback extractor with the comparison schema"]
async fn live_decision_counterexample() {
    exercise(&DECISION, live(), false).await;
}

async fn exercise(probe: &Probe, extractor: OpenAiExtractor, strict: bool) {
    let fixture = Fixture::new(Role::Editor).await;
    let control = fixture.state.control.as_ref().unwrap();
    let owner = control.create_session(&fixture.paul, 180).unwrap();
    let member = control.create_session(&fixture.laura, 180).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let http = Http::start(
        fixture
            .state
            .clone()
            .with_memory_sandbox(
                dir.path(),
                BINDINGS,
                extractor.with_preference_comparisons(),
                None,
            )
            .unwrap(),
    )
    .await;
    let shared = BINDINGS[2].0;
    let mut receipts = vec![];
    let mut cutoff = 0;
    for (i, writer) in [&owner, &member].into_iter().enumerate() {
        let reply = http
            .call(
                writer,
                "capture",
                json!({
                    "destination":shared, "messageId": format!("schedule-{i}"), "text":probe.turns[i].0
                }),
            )
            .await;
        let source = structured(&reply)["source"].clone();
        let receipt: Source = serde_json::from_value(source.clone()).unwrap();
        assert!(!receipt.source_id.is_empty() && !receipt.revision.is_empty());
        receipts.push(source);
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let reply = http
                    .call(writer, "memory_status", json!({"destination":shared}))
                    .await;
                let state = structured(&reply);
                assert_eq!(state["exhausted"], 0, "projection rejected for turn {i}");
                if state["queued"] == 0 && state["leased"] == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        if i == 0 {
            // Server acquisition time has second precision. Separate commits
            // even on the fast mock so the as-of snapshot excludes turn 2.
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            cutoff = now.as_secs();
            tokio::time::sleep(Duration::from_secs(cutoff + 1) - now).await;
        }
    }
    assert_ne!(receipts[0]["sourceId"], receipts[1]["sourceId"]);
    let mut authors = [None, None];
    let direct = [probe.turns[0].1, probe.turns[1].1];
    // Preserve the frozen three measurements before checking history.
    for (n, query) in [direct[0], direct[1], probe.question, probe.question]
        .into_iter()
        .enumerate()
    {
        let historical = n == 3;
        let mut args = json!({"query":query});
        if historical {
            args["knownAt"] = json!(cutoff);
        }
        let result = http.call(&member, "recall", args).await;
        let page = structured(&result);
        assert_eq!(page["partial"], false);
        assert!(page.get("insufficientBudget").is_none());
        let mut ranks = [None, None];
        for (index, hit) in page["facts"].as_array().unwrap().iter().enumerate() {
            let i = receipts
                .iter()
                .position(|r| hit["sources"] == json!([r]))
                .expect("missing, merged or unknown receipt");
            let (quote, _, status) = probe.turns[i];
            assert_eq!(hit["vaultId"], BINDINGS[2].1);
            assert_eq!(hit["by"], "user");
            assert_eq!(hit["kind"], "decision");
            assert!(hit.get("causalLink").is_none());
            assert!(hit.get("citation").is_none());
            assert_eq!(
                hit["time"]["recordedAt"].as_u64().unwrap() <= cutoff,
                i == 0
            );
            assert!(
                !historical || i == 0,
                "future contribution in historical snapshot"
            );
            assert_eq!(
                hit["value"].as_str().unwrap().trim_end_matches('.'),
                quote.trim_end_matches('.')
            );
            let actor = hit["contributorRef"].as_str().unwrap();
            assert!(!actor.is_empty() && !BINDINGS.iter().any(|(name, _)| name == &actor));
            let known = authors[i].get_or_insert_with(|| actor.to_owned());
            assert_eq!(known.as_str(), actor);
            if let Some(other) = &authors[1 - i] {
                assert_ne!(other, actor)
            }
            if hit["status"] == status {
                assert!(ranks[i].replace(index + 1).is_none());
            } else {
                eprintln!(
                    "turn {i} status mismatch: expected {status}, got {}",
                    hit["status"]
                );
            }
        }
        let proposal = usize::from(probe.turns[0].2 != "proposed");
        let target = match n {
            0 | 1 => n,
            2 => probe.target,
            _ => 0,
        };
        eprintln!(
            "query={query:?} verified proposal rank={:?}, confirmed rank={:?}, historical={historical}, target rank={:?}",
            ranks[proposal], ranks[1-proposal], ranks[target]
        );
        if strict {
            match n {
                0 | 1 => assert_eq!(ranks[n], Some(1), "direct lookup {query}"),
                2 => assert!(
                    ranks.iter().all(Option::is_some),
                    "question {query} missing evidence {ranks:?}"
                ),
                _ => assert_eq!(ranks, [Some(1), None]),
            }
        }
    }
    http.stop().await;
}
