//! Public loopback route, authenticated sessions, disposable vaults and durable
//! worker. Both fixtures exercise the same publication and recall path.
use super::*;

const FIRST: &str = "For Fjord, I prefer amber over indigo.";
const SECOND: &str = "Pour Fjord, je préfère amber à indigo.";
const REVERSE: &str = "For Fjord, I prefer indigo over amber.";

fn selected(preferred: &str, alternative: &str) -> String {
    json!({"claims":[{"quote":1,"kind":"preference","status":"confirmed","group":null,"entities":[]}],
        "comparisons":[{"quote":1,"context":"Fjord","preferred":preferred,"alternative":alternative}]}).to_string()
}

#[tokio::test]
async fn contributions_consolidate_only_with_visible_receipts() {
    let plus = selected("amber", "indigo");
    let minus = selected("indigo", "amber");
    let model = Model::spawn(vec![
        plus.clone(),
        plus.clone(),
        minus.clone(),
        plus.clone(),
        minus,
        plus,
    ]);
    exercise_preferences(OpenAiExtractor::new(&model.url, "synthetic").unwrap()).await;
    for text in [FIRST, SECOND, REVERSE, SECOND, REVERSE, FIRST] {
        model.assert_delta("user", text);
    }
    model.close();
}

#[tokio::test]
#[ignore = "requires a dedicated local model with the comparison schema"]
async fn live_consolidation_on_two_contributors() {
    let url = std::env::var("MEMORY_TRIAL_MODEL_URL").unwrap();
    let name = std::env::var("MEMORY_TRIAL_MODEL_NAME").unwrap();
    exercise_preferences(OpenAiExtractor::new(&url, &name).unwrap()).await;
}

async fn insert(
    http: &Http,
    session: &SecretString,
    dest: &str,
    key: &str,
    text: &str,
    dates: (i64, i64),
    parent: Option<&Value>,
) -> Value {
    let mut args = json!({"destination":dest,"messageId":key,"text":text,"validFrom":dates.0,"validUntil":dates.1});
    if let Some(p) = parent {
        args["parent"] = p.clone()
    }
    let result = http.call(session, "capture", args.clone()).await;
    let receipt = structured(&result)["source"].clone();
    assert!(receipt["revision"].is_string());
    let retry = http.call(session, "capture", args).await;
    assert_eq!(structured(&retry)["source"], receipt);
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let reply = http
                .call(session, "memory_status", json!({"destination":dest}))
                .await;
            let info = structured(&reply);
            assert_eq!(info["exhausted"], 0, "model output refused");
            if info["queued"] == 0 && info["leased"] == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    receipt
}

async fn facts(http: &Http, session: &SecretString, valid_at: i64) -> Vec<Value> {
    let reply = http
        .call(
            session,
            "recall",
            json!({"query":"Fjord","validAt":valid_at}),
        )
        .await;
    let response = structured(&reply);
    assert_eq!(response["partial"], false);
    assert!(response.get("insufficientBudget").is_none(), "{response}");
    response["facts"].as_array().unwrap().clone()
}

fn supported(hits: &[Value], receipt: &Value) -> Value {
    hits.iter()
        .find(|f| {
            f["preference"]["evidence"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|e| &e["source"] == receipt))
        })
        .unwrap_or_else(|| panic!("missing preference receipt in {hits:?}"))
        .clone()
}

async fn exercise_preferences(extractor: OpenAiExtractor) {
    let fixture = Fixture::new(Role::Editor).await;
    let control = fixture.state.control.as_ref().unwrap();
    let owner = control.create_session(&fixture.paul, 480).unwrap();
    let member = control.create_session(&fixture.laura, 480).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let host = || {
        fixture
            .state
            .clone()
            .with_memory_sandbox(
                dir.path(),
                BINDINGS,
                extractor.clone().with_preference_comparisons(),
                None,
            )
            .unwrap()
    };
    let http = Http::start(host()).await;
    let scope = "shared";
    for spoof in [
        json!({"speaker":"assistant_final"}),
        json!({"contributorRef":"somebody"}),
        json!({"actor":"somebody"}),
        json!({"validFrom":300,"validUntil":300}),
    ] {
        let mut args = json!({"destination":"shared","messageId":"blocked","text":FIRST});
        args.as_object_mut()
            .unwrap()
            .extend(spoof.as_object().unwrap().clone());
        denied(&http.call(&owner, "capture", args).await);
    }
    // A client cannot supply an acquisition clock or promote an assistant role.
    denied(&http.call(&owner,"capture",json!({"destination":"shared","messageId":"clock-spoof","text":FIRST,"recordedAt":5})).await);
    let a = insert(&http, &owner, scope, "first", FIRST, (100, 300), None).await;
    let b = insert(&http, &owner, scope, "other", SECOND, (150, 400), None).await;
    let hits = facts(&http, &member, 200).await;
    assert_eq!(hits.len(), 1, "{hits:?}");
    let first = supported(&hits, &a);
    let actor = first["contributorRef"].as_str().unwrap();
    assert_eq!(actor.len(), 32);
    assert_eq!(first["by"], "user");
    assert_eq!(first["preference"]["state"], "repeated");
    let key = first["preference"]["id"].as_str().unwrap();
    assert_eq!(key.len(), 32);
    let future = http
        .call(
            &member,
            "recall",
            json!({"query":"Fjord","validAt":200,"knownAt":10}),
        )
        .await;
    assert_eq!(structured(&future)["facts"], json!([]));
    let rows = first["preference"]["evidence"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for (receipt, value, start) in [(&a, FIRST, 100), (&b, SECOND, 150)] {
        let proof = rows.iter().find(|r| &r["source"] == receipt).unwrap();
        assert_eq!(proof["time"]["validFrom"], start);
        assert!(proof["time"]["recordedAt"].as_i64().unwrap() > start);
        assert_eq!(proof["preferred"], "amber");
        assert_eq!(proof["value"], value);
    }
    assert!(facts(&http, &member, 99).await.is_empty());
    let change = insert(&http, &owner, scope, "later", REVERSE, (300, 500), None).await;
    let overlap = facts(&http, &member, 300).await;
    assert_eq!(overlap.len(), 1);
    let conflict = supported(&overlap, &b);
    assert_eq!(conflict["preference"]["id"], key);
    assert!(conflict["preference"]["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["preferred"] == "indigo" && e["source"] == change));
    assert_eq!(conflict["preference"]["id"], key);
    assert_eq!(conflict["preference"]["state"], "conflicting");
    assert_eq!(
        conflict["preference"]["evidence"].as_array().unwrap().len(),
        2
    );
    assert_eq!(supported(&overlap, &change), conflict);
    // A correction changes validity, never the number of independent receipts.
    let corrected = insert(&http, &owner, scope, "other", SECOND, (150, 300), Some(&b)).await;
    assert_ne!(b, corrected);
    let old = facts(&http, &member, 299).await;
    assert_eq!(
        supported(&old, &corrected)["preference"]["state"],
        "repeated"
    );
    assert!(!json!(old)
        .to_string()
        .contains(b["revision"].as_str().unwrap()));
    let current = facts(&http, &member, 300).await;
    assert_eq!(current.len(), 1);
    assert_eq!(
        supported(&current, &change)["preference"]["state"],
        "reported"
    );
    assert!(facts(&http, &member, 500).await.is_empty());
    let other = insert(&http, &member, scope, "first", REVERSE, (100, 300), None).await;
    let private = insert(
        &http,
        &owner,
        BINDINGS[0].0,
        "first",
        FIRST,
        (100, 300),
        None,
    )
    .await;
    let visible = facts(&http, &member, 200).await;
    assert_eq!(visible.len(), 2, "{visible:?}");
    assert!(!json!(visible)
        .to_string()
        .contains(private["sourceId"].as_str().unwrap()));
    let second = supported(&visible, &other);
    assert_ne!(second["contributorRef"], actor);
    assert_eq!(second["preference"]["state"], "reported");
    assert_eq!(supported(&visible, &a)["preference"]["state"], "repeated");
    control.revoke("laura", "shared").unwrap();
    assert!(facts(&http, &member, 200).await.is_empty());
    control
        .grant("laura", "shared", Role::Editor, &["shared".into()])
        .unwrap();
    http.stop().await;
    let http = Http::start(host()).await;
    let after = facts(&http, &member, 200).await;
    assert_eq!(supported(&after, &a)["contributorRef"], actor);
    assert_eq!(supported(&after, &a)["preference"]["id"], key);
    let erase = |src: &Value| json!({"destination":"shared","source":src});
    for (caller, ticket) in [(&member, &corrected), (&owner, &b)] {
        denied(
            &http
                .call(caller, "forget_contribution", erase(ticket))
                .await,
        );
    }
    for receipt in [&corrected, &a] {
        let reply = http
            .call(&owner, "forget_contribution", erase(receipt))
            .await;
        assert_eq!(structured(&reply)["forgotten"], true);
        let hits = facts(&http, &member, 200).await;
        assert!(!json!(hits)
            .to_string()
            .contains(receipt["sourceId"].as_str().unwrap()));
        assert_eq!(supported(&hits, &other)["preference"]["state"], "reported");
        if receipt == &corrected {
            assert_eq!(supported(&hits, &a)["preference"]["state"], "reported");
        } else {
            assert_eq!(hits.len(), 1);
        }
    }
    // Erasing shared support must preserve the owner's independent private fact.
    let priv_hits = facts(&http, &owner, 200).await;
    let local = supported(&priv_hits, &private);
    assert_ne!(local["contributorRef"], actor);
    assert_eq!(local["preference"]["state"], "reported");
    assert_eq!(local["vaultId"], BINDINGS[0].1);
    http.stop().await;
}
