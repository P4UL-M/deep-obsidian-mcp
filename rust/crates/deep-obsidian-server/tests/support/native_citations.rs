use super::*;

// Frozen before running either extractor. Search only for the target name:
// the dependent observation does not repeat it or share a graph label.
const ANCHOR: &str = "The rotor at Cedar stopped.";
const EFFECT: &str = "Le débit baisse.";
const CAUSE: &str = "Le débit baisse. Cela se produit à cause de [ref].";
const ORDER: &str = "The beacon dimmed. This happened after [ref].";
const PLAN: &str = "I propose Tuesday for the Lyra launch.";
const CONFIRM: &str = "Decision: The launch is on Friday. This decision refers to [ref].";

struct Journal<'a> {
    http: &'a Http,
    owner: &'a SecretString,
    member: &'a SecretString,
}

impl Journal<'_> {
    async fn publish(
        &self,
        owner: bool,
        destination: &str,
        id: &str,
        text: &str,
        reference: Option<&Value>,
        parent: Option<&Value>,
    ) -> Value {
        let user = if owner { self.owner } else { self.member };
        let mut args = json!({"destination":destination,"messageId":id,"text":text});
        if let Some(r) = reference {
            args["reference"] = r.clone()
        }
        if let Some(r) = parent {
            args["parent"] = r.clone()
        }
        let result = self.http.call(user, "capture", args.clone()).await;
        let receipt = structured(&result)["source"].clone();
        assert!(receipt["revision"].is_string());
        assert_eq!(
            structured(&self.http.call(user, "capture", args).await)["source"],
            receipt
        );
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let r = self
                    .http
                    .call(user, "memory_status", json!({"destination":destination}))
                    .await;
                let state = structured(&r);
                assert_eq!(state["exhausted"], 0, "projection rejected for {id}");
                if state["queued"] == 0 && state["leased"] == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        receipt
    }
    async fn lookup(&self, reader: &SecretString, q: &str, cutoff: Option<i64>) -> Vec<Value> {
        let mut args = json!({"query":q});
        if let Some(t) = cutoff {
            args["knownAt"] = json!(t);
        }
        let reply = self.http.call(reader, "recall", args).await;
        let page = structured(&reply);
        assert_eq!(page["partial"], false);
        assert!(page.get("insufficientBudget").is_none());
        page["facts"].as_array().unwrap().clone()
    }
    async fn reject(&self, key: &str, src: &Value) {
        denied(
            &self
                .http
                .call(
                    self.owner,
                    "capture",
                    json!({"destination":"shared","messageId":key,"text":CAUSE,"reference":src}),
                )
                .await,
        );
    }
}

fn linked(hits: &[Value], child: &Value, parent: &Value, kind: &str) -> Value {
    let hit = hits
        .iter()
        .find(|f| f["sources"] == json!([child]))
        .unwrap_or_else(|| panic!("missing linked fact: {hits:?}"));
    let edge = &hit["citation"];
    assert_eq!(edge["kind"], kind, "{hit:?}");
    assert!(edge["proof"].as_str().unwrap().ends_with("[ref]."));
    let parent_fact = &edge["target"];
    assert_eq!(parent_fact["sources"], json!([parent]));
    assert_eq!(parent_fact["vaultId"], BINDINGS[2].1);
    assert_eq!(hit["vaultId"], BINDINGS[2].1);
    assert_eq!(hit["by"], "user");
    assert_eq!(parent_fact["by"], "user");
    assert!(hit["contributorRef"].is_string() && parent_fact["contributorRef"].is_string());
    assert_ne!(hit["contributorRef"], parent_fact["contributorRef"]);
    assert!(
        hit["time"]["recordedAt"].as_i64().unwrap()
            >= parent_fact["time"]["recordedAt"].as_i64().unwrap()
    );
    assert!(parent_fact.get("citation").is_none());
    hit.clone()
}

fn reply(kind: &str, status: &str, link: Option<&str>) -> String {
    let one = json!({"quote":1,"kind":kind,"status":status,"group":null,"entities":[]});
    let links: Vec<_> = link
        .into_iter()
        .map(|k| json!({"kind":k,"fact":1,"proof":2}))
        .collect();
    json!({"claims":[one],"links":links}).to_string()
}

#[tokio::test]
async fn explicit_receipts_control_graph_scope_and_visibility() {
    let simple = reply("observation", "confirmed", None);
    let kind = |k| reply("observation", "confirmed", Some(k));
    let model = Model::spawn(vec![
        simple.clone(),
        kind("caused_by"),
        kind("after"),
        reply("decision", "proposed", None),
        reply("decision", "confirmed", Some("refers_to")),
        simple.clone(),
        kind("after"),
        simple.clone(),
        kind("caused_by"),
        kind("caused_by"),
    ]);
    exercise(
        OpenAiExtractor::new(&model.url, "synthetic").unwrap(),
        false,
    )
    .await;
    for turn in [
        ANCHOR,
        CAUSE,
        ORDER,
        PLAN,
        CONFIRM,
        "The private sensor failed.",
        ORDER,
        "The Cedar rotor was inspected.",
        CAUSE,
        "The light blinked. This happened after [ref].",
    ] {
        let wire = turn.replace(". ", ".\n2. ");
        model.assert_delta("user", &wire);
    }
    model.assert_idle();
    model.close();
}

#[tokio::test]
#[ignore = "uses an isolated local extractor with the links schema"]
async fn live_receipts_with_a_configurable_local_model() {
    let endpoint = std::env::var("MEMORY_TRIAL_MODEL_URL").unwrap();
    let model = std::env::var("MEMORY_TRIAL_MODEL_NAME").unwrap();
    exercise(OpenAiExtractor::new(&endpoint, &model).unwrap(), true).await;
}

async fn exercise(extractor: OpenAiExtractor, live: bool) {
    let fixture = Fixture::new(Role::Editor).await;
    let control = fixture.state.control.as_ref().unwrap();
    let owner = control.create_session(&fixture.paul, 480).unwrap();
    let member = control.create_session(&fixture.laura, 480).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let host = || {
        fixture
            .state
            .clone()
            .with_memory_sandbox(
                tmp.path(),
                BINDINGS,
                extractor.clone().with_cited_relations(),
                None,
            )
            .unwrap()
    };
    let http = Http::start(host()).await;
    let app = Journal {
        http: &http,
        owner: &owner,
        member: &member,
    };
    let scope = BINDINGS[2].0;
    let list = http.rpc(&owner, "tools/list", json!({})).await;
    let capture = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "capture")
        .unwrap();
    assert_eq!(
        capture["inputSchema"]["properties"]["reference"],
        capture["inputSchema"]["properties"]["parent"]
    );
    assert_eq!(
        capture["inputSchema"]["properties"]["reference"]["additionalProperties"],
        false
    );
    let old = app.publish(true, scope, "anchor", ANCHOR, None, None).await;
    let direct = app.lookup(&member, "Cedar", None).await;
    assert_eq!(direct.len(), 1);
    assert_eq!(direct[0]["sources"], json!([old]));
    assert_eq!(direct[0]["status"], "confirmed");
    let epoch = direct[0]["time"]["recordedAt"].as_i64().unwrap();
    // Acquisition timestamps are server-issued seconds.
    tokio::time::sleep(Duration::from_millis(1050)).await;
    let dependent = app
        .publish(false, scope, "effect", CAUSE, Some(&old), None)
        .await;
    let hits = app.lookup(&member, "Cedar", None).await;
    let fact = linked(&hits, &dependent, &old, "caused_by");
    assert_eq!(fact["value"], EFFECT);
    assert_eq!(
        fact["citation"]["proof"],
        "Cela se produit à cause de [ref]."
    );
    assert_eq!(fact["citation"]["target"]["value"], ANCHOR);
    assert_eq!(app.lookup(&member, "Cedar", Some(epoch)).await.len(), 1);
    let temporal = app
        .publish(false, scope, "sequence", ORDER, Some(&old), None)
        .await;
    let hits = app.lookup(&owner, "beacon", None).await;
    let order = linked(&hits, &temporal, &old, "after");
    assert!(order.get("causalLink").is_none());
    let offer = app.publish(true, scope, "offer", PLAN, None, None).await;
    let answer = app
        .publish(false, scope, "answer", CONFIRM, Some(&offer), None)
        .await;
    let hits = app.lookup(&owner, "Lyra", None).await;
    let decision = linked(&hits, &answer, &offer, "refers_to");
    assert_eq!(decision["citation"]["target"]["status"], "proposed");
    assert_eq!(decision["status"], "confirmed");
    assert!(decision.get("causalLink").is_none());
    control.revoke("laura", scope).unwrap();
    assert!(app.lookup(&member, "Cedar", None).await.is_empty());
    denied(
        &http
            .call(
                &member,
                "capture",
                json!({"destination":scope,"messageId":"blocked","text":ORDER,"reference":old}),
            )
            .await,
    );
    control
        .grant("laura", scope, Role::Editor, &[scope.into()])
        .unwrap();
    let private = app
        .publish(
            true,
            BINDINGS[0].0,
            "different",
            "The private sensor failed.",
            None,
            None,
        )
        .await;
    app.reject("leak", &private).await;
    let hits = app.lookup(&member, "Cedar", None).await;
    assert!(!json!(hits)
        .to_string()
        .contains(private["sourceId"].as_str().unwrap()));
    app.publish(false, scope, "effect", ORDER, Some(&old), Some(&dependent))
        .await;
    let hits = app.lookup(&owner, "Cedar", None).await;
    assert!(!json!(hits)
        .to_string()
        .contains(dependent["revision"].as_str().unwrap()));
    assert!(hits.iter().all(|h| h["citation"]["kind"] != "caused_by"));
    let linked_at = hits
        .iter()
        .find(|f| f["citation"]["kind"] == "after")
        .unwrap()["time"]["recordedAt"]
        .as_i64()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1050)).await;
    let corrected = app
        .publish(
            true,
            scope,
            "anchor",
            "The Cedar rotor was inspected.",
            None,
            Some(&old),
        )
        .await;
    app.reject("stale", &old).await;
    let hits = app.lookup(&member, "Cedar", None).await;
    assert!(hits.iter().all(|f| f.get("citation").is_none()));
    let historic = app.lookup(&member, "Cedar", Some(linked_at)).await;
    linked(&historic, &temporal, &old, "after");
    let rebound = app
        .publish(false, scope, "follow", CAUSE, Some(&corrected), None)
        .await;
    http.stop().await;
    let http = Http::start(host()).await;
    let app = Journal {
        http: &http,
        owner: &owner,
        member: &member,
    };
    let hits = app.lookup(&member, "Cedar", None).await;
    linked(&hits, &rebound, &corrected, "caused_by");
    let remove = |source: &Value| json!({"destination":scope,"source":source});
    denied(
        &http
            .call(&member, "forget_contribution", remove(&corrected))
            .await,
    );
    assert_eq!(
        structured(
            &http
                .call(&owner, "forget_contribution", remove(&corrected))
                .await
        )["forgotten"],
        true
    );
    for known in [None, Some(linked_at)] {
        let hits = app.lookup(&member, "débit", known).await;
        assert!(hits.iter().all(|f| f.get("citation").is_none()));
        assert!(!json!(hits)
            .to_string()
            .contains(old["sourceId"].as_str().unwrap()));
    }
    if !live {
        // Even a model that incorrectly votes for cause cannot turn a
        // chronological remark into a causal assertion.
        app.publish(
            false,
            scope,
            "negative",
            "The light blinked. This happened after [ref].",
            Some(&offer),
            None,
        )
        .await;
        let hits = app.lookup(&owner, "blinked", None).await;
        assert_eq!(hits.len(), 1);
        assert!(hits[0].get("citation").is_none());
    }
    assert_eq!(
        structured(
            &http
                .call(&member, "forget_contribution", remove(&answer))
                .await
        )["forgotten"],
        true
    );
    let hits = app.lookup(&owner, "Lyra", None).await;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["sources"], json!([offer]));
    http.stop().await;
}
