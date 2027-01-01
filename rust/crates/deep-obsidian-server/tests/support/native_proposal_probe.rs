//! Frozen before inference. A French question targets an earlier English
//! proposal while a later, independently authored confirmation competes.
use super::*;

#[tokio::test]
#[ignore = "requires a synthetic loopback extractor with the comparison schema"]
async fn held_out_proposal_before_another_contributors_confirmation() {
    let turns = [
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
    ];
    let question =
        "Pour Zephyr, quel jour avait été suggéré pour la répétition avant la décision finale ?";
    let fixture = Fixture::new(Role::Editor).await;
    let control = fixture.state.control.as_ref().unwrap();
    let owner = control.create_session(&fixture.paul, 180).unwrap();
    let member = control.create_session(&fixture.laura, 180).unwrap();
    let url = std::env::var("MEMORY_TRIAL_MODEL_URL").unwrap();
    let model = std::env::var("MEMORY_TRIAL_MODEL_NAME").unwrap();
    let extractor = OpenAiExtractor::new(&url, &model)
        .unwrap()
        .with_preference_comparisons();
    let dir = tempfile::tempdir().unwrap();
    let http = Http::start(
        fixture
            .state
            .clone()
            .with_memory_sandbox(dir.path(), BINDINGS, extractor, None)
            .unwrap(),
    )
    .await;
    let shared = BINDINGS[2].0;
    let mut receipts = vec![];
    for (i, writer) in [&owner, &member].into_iter().enumerate() {
        let reply = http
            .call(
                writer,
                "capture",
                json!({
                    "destination":shared, "messageId": format!("schedule-{i}"), "text":turns[i].0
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
    }
    assert_ne!(receipts[0]["sourceId"], receipts[1]["sourceId"]);
    let mut authors = [None, None];
    for query in [turns[0].1, turns[1].1, question] {
        let result = http.call(&member, "recall", json!({"query":query})).await;
        let page = structured(&result);
        assert_eq!(page["partial"], false);
        let mut ranks = [None, None];
        for (index, hit) in page["facts"].as_array().unwrap().iter().enumerate() {
            let i = receipts
                .iter()
                .position(|r| hit["sources"] == json!([r]))
                .expect("missing, merged or unknown receipt");
            let (quote, _, status) = turns[i];
            assert_eq!(hit["vaultId"], BINDINGS[2].1);
            assert_eq!(hit["by"], "user");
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
                ranks[i] = Some(index + 1);
            } else {
                eprintln!(
                    "turn {i} status mismatch: expected {status}, got {}",
                    hit["status"]
                );
            }
        }
        eprintln!(
            "query={query:?} verified proposal rank={:?}, confirmed rank={:?}",
            ranks[0], ranks[1]
        );
    }
    http.stop().await;
}
