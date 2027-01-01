//! Synthetic POSTs through the service router, including the control-session
//! middleware. No real vault, persistent service or client history is used.

use super::{denied, structured, AppState, Fixture, Role};
use crate::trial_model::Model;
use deep_obsidian_memory::{OpenAiExtractor, Source};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{json, Value};
use std::time::Duration;

const BINDINGS: &[(&str, &str)] = &[("paul", "v1"), ("laura", "v2"), ("shared", "v3")];
const PRIVATE: &str = "Decision: Launch on Friday";
const SHARED: &str = "Decision: Launch on Monday";

struct Http {
    endpoint: String,
    client: reqwest::Client,
    server: tokio::task::JoinHandle<()>,
}

impl Http {
    async fn start(state: AppState) -> Self {
        let config = state.config.clone();
        let router = deep_obsidian_server::bootstrap::http_router(&config, state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "http://{}{}",
            listener.local_addr().unwrap(),
            config.http.mcp_path
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self {
            endpoint,
            client,
            server,
        }
    }

    async fn rpc(&self, session: &SecretString, method: &str, params: Value) -> Value {
        let response = self
            .client
            .post(&self.endpoint)
            .bearer_auth(session.expose_secret())
            .json(&json!({"jsonrpc":"2.0", "id":7, "method":method, "params":params}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let reply: Value = response.json().await.unwrap();
        assert_eq!(reply["id"], 7);
        reply
    }

    async fn stop(mut self) {
        self.server.abort();
        let _ = (&mut self.server).await;
    }

    async fn catalog(&self, session: &SecretString) -> Vec<String> {
        let response = self.rpc(session, "tools/list", json!({})).await;
        response["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect()
    }

    async fn call(&self, session: &SecretString, tool: &str, args: Value) -> Value {
        self.rpc(
            session,
            "tools/call",
            json!({"name":tool, "arguments":args}),
        )
        .await
    }

    async fn recall(&self, session: &SecretString) -> Value {
        let response = self
            .call(session, "recall", json!({"query":"Launch"}))
            .await;
        let result = structured(&response);
        assert_eq!(result["partial"], false);
        for omitted in [
            "notes",
            "passages",
            "chunks",
            "documents",
            "text",
            "excerpts",
        ] {
            assert!(result.get(omitted).is_none());
        }
        let facts = result["facts"].as_array().unwrap();
        for hit in facts {
            assert!(hit.get("noteRefs").is_none());
            assert!(hit.get("text").is_none());
            assert_eq!(hit["kind"], "decision");
            assert_eq!(hit["status"], "confirmed");
        }

        result["facts"].clone()
    }

    async fn capture(
        &self,
        session: &SecretString,
        destination: &str,
        id: &str,
        quote: &str,
    ) -> Source {
        let text = format!("{quote}.");
        let started = std::time::Instant::now();
        let response = self
            .call(
                session,
                "capture",
                json!({"destination":destination,"messageId":id,"text":text}),
            )
            .await;
        let receipt_time = started.elapsed();
        let source: Source =
            serde_json::from_value(structured(&response)["source"].clone()).unwrap();
        assert!(!source.source_id.is_empty() && !source.revision.is_empty());
        assert!(!response.to_string().contains(quote));
        // Capture is a durable acknowledgement. Never drive the worker directly.
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                // A serialized model endpoint can delay query encoding while
                // the worker is writing. Inspect the durable lifecycle state
                // instead of repeatedly embedding a poll query.
                let status = self
                    .call(session, "memory_status", json!({"destination":destination}))
                    .await;
                let stats = structured(&status);
                assert_eq!(stats["exhausted"], 0, "model output repeatedly rejected");
                if stats["leased"] != 0 || stats["queued"] != 0 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                let hits = self.recall(session).await;
                if hits
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|hit| hit["sources"] == json!([source]))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("worker did not publish approved evidence");
        eprintln!(
            "synthetic MCP capture receipt {:?}, first visible recall {:?}",
            receipt_time,
            started.elapsed()
        );
        source
    }
}

impl Drop for Http {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn assert_facts(facts: &Value, allowed: &[(&str, &str, &Source)]) {
    let hits = facts.as_array().unwrap();
    assert_eq!(hits.len(), allowed.len());
    for (vault, value, source) in allowed {
        assert!(
            hits.iter().any(|hit| {
                hit["vaultId"] == *vault
                    && hit["value"]
                        .as_str()
                        .is_some_and(|v| v.trim_end_matches('.') == *value)
                    && hit["sources"] == json!([source])
            }),
            "missing or incorrect source: {facts}"
        );
    }
}

#[tokio::test]
async fn authenticated_native_capture_and_recall_through_http() {
    exercise(None).await;
}

#[tokio::test]
#[ignore = "requires a dedicated local model and explicit synthetic trial configuration"]
async fn local_model_through_authenticated_mcp_http() {
    let url = std::env::var("MEMORY_TRIAL_MODEL_URL").unwrap();
    let name = std::env::var("MEMORY_TRIAL_MODEL_NAME").unwrap();
    exercise(Some(OpenAiExtractor::new(&url, &name).unwrap())).await;
}

async fn exercise(live: Option<OpenAiExtractor>) {
    let fixture = Fixture::new(Role::Reader).await;
    let control = fixture.state.control.as_ref().unwrap();
    let owner = control.create_session(&fixture.paul, 180).unwrap();
    let member = control.create_session(&fixture.laura, 180).unwrap();
    let outsider = control.create_session(&fixture.outsider, 180).unwrap();
    let disabled = Http::start(fixture.state.clone()).await;
    let tools = disabled.catalog(&owner).await;
    assert!(!tools
        .iter()
        .any(|name| matches!(name.as_str(), "capture" | "recall")));
    denied(
        &disabled
            .call(&owner, "recall", json!({"query":"Launch"}))
            .await,
    );
    disabled.stop().await;

    let state = tempfile::tempdir().unwrap();
    let response = |quote: &str| {
        json!({"claims":[{
            "quote": quote,
            "kind": "decision",
            "status": "confirmed",
            "group": null,
            "entities": ["Launch"]
        }]})
        .to_string()
    };
    let encoder = live
        .as_ref()
        .and_then(|_| std::env::var("MEMORY_TRIAL_EMBEDDINGS_URL").ok())
        .map(|url| {
            deep_obsidian_memory::Encoder::new(
                &url,
                &std::env::var("MEMORY_TRIAL_EMBEDDINGS_NAME").unwrap(),
            )
            .unwrap()
        });
    let mock = live
        .is_none()
        .then(|| Model::spawn(vec![response(PRIVATE), response(SHARED)]));
    let extractor = live
        .unwrap_or_else(|| OpenAiExtractor::new(&mock.as_ref().unwrap().url, "synthetic").unwrap());
    let start = || {
        fixture
            .state
            .clone()
            .with_memory_sandbox(state.path(), BINDINGS, extractor.clone(), encoder.clone())
            .unwrap()
    };
    let http = Http::start(start()).await;
    let list = http.rpc(&owner, "tools/list", json!({})).await;
    let capture = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "capture")
        .unwrap();
    assert!(capture["inputSchema"]["properties"]
        .get("reference")
        .is_none());
    let tools = http.catalog(&owner).await;
    for name in ["capture", "recall", "read_file", "load_knowledge"] {
        assert!(tools.iter().any(|n| n == name), "missing {name}");
    }
    let missing_auth = http
        .client
        .post(&http.endpoint)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {"name": "recall", "arguments": {"query":"Launch"}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_auth.status(), reqwest::StatusCode::UNAUTHORIZED);

    let args = json!({"destination":"shared","messageId":"blocked","text":"Launch on Saturday"});
    denied(&http.call(&member, "capture", args.clone()).await);
    denied(&http.call(&outsider, "capture", args.clone()).await);
    let mut disabled_reference = args.clone();
    disabled_reference["reference"] = json!({"sourceId":"other","revision":"rev"});
    denied(&http.call(&owner, "capture", disabled_reference).await);
    let mut foreign = args.clone();
    foreign["destination"] = json!("laura");
    denied(&http.call(&owner, "capture", foreign).await);
    for (field, forged) in [
        ("speaker", "assistant_final"),
        ("vault", "v1"),
        ("actor", "laura"),
    ] {
        let mut spoofed = args.clone();
        spoofed[field] = json!(forged);
        denied(&http.call(&owner, "capture", spoofed).await);
    }
    assert_facts(&http.recall(&owner).await, &[]);
    if let Some(model) = &mock {
        model.assert_idle();
    }

    let private = http.capture(&owner, "paul", "private-1", PRIVATE).await;
    let replay = json!({"destination":"paul","messageId":"private-1","text":format!("{PRIVATE}.")});
    let duplicate = http.call(&owner, "capture", replay.clone()).await;
    assert_eq!(structured(&duplicate)["source"], json!(private));
    let mut divergent = replay;
    divergent["text"] = json!("Decision: Launch on Saturday.");
    denied(&http.call(&owner, "capture", divergent).await);
    let status = http
        .call(&owner, "memory_status", json!({"destination":"paul"}))
        .await;
    assert_eq!(structured(&status)["committed"], 1);
    assert_eq!(structured(&status)["queued"], 0);
    denied(
        &http
            .call(&member, "memory_status", json!({"destination":"paul"}))
            .await,
    );
    denied(
        &http
            .call(&owner, "recall", json!({"query":"Launch","vault":"v2"}))
            .await,
    );
    if let Some(model) = &mock {
        model.assert_delta("user", &format!("{PRIVATE}."));
        model.assert_idle();
    }
    let shared = http.capture(&owner, "shared", "shared-1", SHARED).await;
    assert_ne!(private, shared);
    if let Some(model) = &mock {
        model.assert_delta("user", &format!("{SHARED}."));
    }
    let both = [("v1", PRIVATE, &private), ("v3", SHARED, &shared)];
    let common = [("v3", SHARED, &shared)];
    assert_facts(&http.recall(&owner).await, &both);
    let read_at = std::time::Instant::now();
    let visible = http.recall(&member).await;
    eprintln!("synthetic MCP shared reader recall {:?}", read_at.elapsed());
    assert_facts(&visible, &common);
    assert!(!visible.to_string().contains(PRIVATE));

    // The session survives, but its grant does not. Regranting the profile
    // restores the same source instead of extracting a second copy.
    control.revoke("laura", "shared").unwrap();
    assert_facts(&http.recall(&member).await, &[]);
    control
        .grant("laura", "shared", Role::Reader, &["shared".into()])
        .unwrap();
    assert_facts(&http.recall(&member).await, &common);
    http.stop().await;

    let restarted = Http::start(start()).await;
    assert_facts(&restarted.recall(&owner).await, &both);
    assert_facts(&restarted.recall(&member).await, &common);
    restarted.stop().await;
    if let Some(model) = mock {
        model.close();
    }
}

/// A checked receipt survives an unavailable worker. The next HTTP instance
/// must discover the queued job even when the caller never retries capture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unpublished_delta_survives_restart_and_rechecks_its_contributor() {
    let fixture = Fixture::new(Role::Editor).await;
    let control = fixture.state.control.as_ref().unwrap();
    let owner = control.create_session(&fixture.paul, 180).unwrap();
    let member = control.create_session(&fixture.laura, 180).unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = |model: &Model, bindings: &[(&str, &str)]| {
        fixture.state.clone().with_memory_sandbox(
            state.path(),
            bindings,
            OpenAiExtractor::new(&model.url, "fixture").unwrap(),
            None,
        )
    };
    let invalid = Model::spawn(vec![json!({"claims":[{
        "quote":2,"kind":"observation","status":"confirmed","group":null,"entities":[]
    }]})
    .to_string()]);
    let http = Http::start(host(&invalid, BINDINGS).unwrap()).await;
    let args = json!({"destination":"shared","messageId":"pending","text":format!("{SHARED}. Did it ship?")});
    let accepted = http.call(&member, "capture", args).await;
    let receipt: Source = serde_json::from_value(structured(&accepted)["source"].clone()).unwrap();
    invalid.wait_for_delta("user", &format!("{SHARED}.\n2. Did it ship?"));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = http
                .call(&member, "memory_status", json!({"destination":"shared"}))
                .await;
            let info = structured(&status);
            assert_eq!(info["committed"], 0);
            if info["queued"] == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("rejected batch must leave a durable job");
    assert_facts(&http.recall(&owner).await, &[]);
    control.revoke("laura", "shared").unwrap();
    http.stop().await;
    invalid.close();

    let model = Model::spawn(vec![json!({"claims":[{
        "quote":1,"kind":"decision","status":"confirmed","group":null,"entities":["Launch"]
    }]})
    .to_string()]);
    let mut switched = BINDINGS.to_vec();
    switched[0].1 = "v3";
    switched[2].1 = "v1";
    assert!(
        host(&model, &switched).is_err(),
        "reused state under another binding"
    );
    let blocked = Http::start(host(&model, BINDINGS).unwrap()).await;
    assert_facts(&blocked.recall(&owner).await, &[]);
    model.assert_idle();
    control
        .grant("laura", "shared", Role::Editor, &["shared".into()])
        .unwrap();
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let response = blocked.recall(&owner).await;
            if !response.as_array().unwrap().is_empty() {
                assert_facts(&response, &[("v3", SHARED, &receipt)]);
                break;
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    })
    .await
    .expect("an authorized pending job must resume on its own");
    model.assert_delta("user", &format!("{SHARED}.\n2. Did it ship?"));
    blocked.stop().await;
    model.close();
}

/// Fixed bilingual probes, labelled without model judging or retries.
#[tokio::test]
#[ignore = "requires explicit synthetic loopback models"]
async fn held_out_bilingual_receipts() {
    let fixture = Fixture::new(Role::Editor).await;
    let control = fixture.state.control.as_ref().unwrap();
    let owner = control.create_session(&fixture.paul, 180).unwrap();
    let member = control.create_session(&fixture.laura, 180).unwrap();
    let url = std::env::var("MEMORY_TRIAL_MODEL_URL").unwrap();
    let name = std::env::var("MEMORY_TRIAL_MODEL_NAME").unwrap();
    let encoder = std::env::var("MEMORY_TRIAL_EMBEDDINGS_URL")
        .ok()
        .map(|url| {
            deep_obsidian_memory::Encoder::new(
                &url,
                &std::env::var("MEMORY_TRIAL_EMBEDDINGS_NAME").unwrap(),
            )
            .unwrap()
        });

    let dir = tempfile::tempdir().unwrap();
    let extractor = OpenAiExtractor::new(&url, &name).unwrap();
    let http = Http::start(
        fixture
            .state
            .clone()
            .with_memory_sandbox(dir.path(), BINDINGS, extractor, encoder)
            .unwrap(),
    )
    .await;
    let shared = BINDINGS[2].0;
    let private = BINDINGS[0].0;
    // The alias is literal. There is no asserted causal edge between the events.
    let turns = [
        (
            "alias",
            "Le robot Brume est aussi appelé Nimbus.",
            "Brume",
            "What is the other name of the robot?",
            "confirmed",
        ),
        (
            "proposal",
            "I propose Wednesday for the Nimbus calibration.",
            "Wednesday",
            "Quel jour est suggéré pour le réglage du robot ?",
            "proposed",
        ),
        (
            "date",
            "Correction: Nimbus calibration is on Sunday.",
            "Sunday",
            "Which weekday is now agreed for calibration?",
            "confirmed",
        ),
        (
            "event",
            "Le compteur Silex a redémarré à midi.",
            "Silex",
            "Which meter restarted at noon?",
            "confirmed",
        ),
        (
            "later",
            "The workshop lights went out an hour later.",
            "workshop",
            "Quand l’éclairage de l’atelier s’est-il éteint ?",
            "confirmed",
        ),
        (
            "habit",
            "Je préfère voyager en train de nuit.",
            "voyager",
            "What mode of overnight transport do I prefer?",
            "confirmed",
        ),
    ];
    let mut receipts = vec![];
    for (i, (key, text, _, _, _)) in turns.iter().enumerate() {
        let actor = if i == 2 { &member } else { &owner };
        let reply = http
            .call(
                actor,
                "capture",
                json!({"destination":shared,"messageId":key,"text":text}),
            )
            .await;
        receipts.push(structured(&reply)["source"].clone());
    }
    let hidden = http
        .call(
            &owner,
            "capture",
            json!({
                "destination": private,
                "messageId": "separate",
                "text": "Decision: Nimbus calibration is on Saturday."
            }),
        )
        .await;
    let excluded = structured(&hidden)["source"].clone();
    assert!(excluded.is_object());
    tokio::time::timeout(Duration::from_secs(85), async {
        loop {
            let mut active = false;
            for (who, mount) in [(&owner, shared), (&member, shared), (&owner, private)] {
                let reply = http
                    .call(who, "memory_status", json!({"destination":mount}))
                    .await;
                let state = structured(&reply);
                active |= state["queued"] != 0 || state["leased"] != 0;
            }
            if !active {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    // First prove that the private competitor is indexed and retrievable.
    // The test reader has just one grant and never contributed evidence.
    let proof = http
        .call(&owner, "recall", json!({"query":"Saturday"}))
        .await;
    assert!(structured(&proof)["facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["sources"] == json!([excluded])
            && f["value"]
                .as_str()
                .is_some_and(|text| text.contains("Saturday"))));
    control
        .grant("outsider", shared, Role::Reader, &["shared".into()])
        .unwrap();
    let reader = control.create_session(&fixture.outsider, 180).unwrap();
    let check = http
        .call(&reader, "recall", json!({"query":"Saturday"}))
        .await;
    assert!(!structured(&check).to_string().contains("Saturday"));
    assert!(!structured(&check)
        .to_string()
        .contains(excluded["sourceId"].as_str().unwrap()));
    let mut top = 0;
    let mut extracted = 0;
    let mut attributed = 0;
    for (index, (key, span, exact, question, status)) in turns.into_iter().enumerate() {
        let mut ranks = [None; 2];
        let mut observed = None;
        for (i, q) in [exact, question].iter().enumerate() {
            let reply = http.call(&reader, "recall", json!({"query":q})).await;
            let data = structured(&reply);
            assert_eq!(data["partial"], false);
            for (n, item) in data["facts"].as_array().unwrap().iter().enumerate() {
                assert_eq!(item["vaultId"], BINDINGS[2].1);
                assert!(!item.to_string().contains("Saturday"));
                let citations = item["sources"].as_array().unwrap();
                assert!(!citations.contains(&excluded));
                for source in citations {
                    let j = receipts
                        .iter()
                        .position(|v| v == source)
                        .expect("unauthorized or invented receipt");
                    let value = item["value"].as_str().unwrap();
                    assert!(
                        turns[j].1.contains(value) && !value.is_empty(),
                        "invented value or causal edge"
                    );
                }
                if citations.contains(&receipts[index])
                    && span.trim_end_matches('.')
                        == item["value"].as_str().unwrap().trim_end_matches('.')
                {
                    observed = Some((item["status"].clone(), item["by"].clone()));
                    ranks[i] = Some(n + 1);
                }
            }
        }
        let credited = observed
            .as_ref()
            .is_some_and(|(label, by)| label == status && by == "user");
        extracted += usize::from(ranks[0].is_some());
        attributed += usize::from(credited);
        top += usize::from(credited && ranks[1] == Some(1));
        eprintln!(
            "probe {key} direct={:?} paraphrase={:?} projected={observed:?}",
            ranks[0], ranks[1]
        );
    }
    let response = http
        .call(
            &reader,
            "recall",
            json!({"query":"Why did the workshop lights go out?"}),
        )
        .await;
    for hit in structured(&response)["facts"].as_array().unwrap() {
        assert!(turns
            .iter()
            .any(|row| row.1.contains(hit["value"].as_str().unwrap())));
        assert!(hit.get("cause").is_none());
    }
    eprintln!("authorized exact receipt {extracted}/6, role and status {attributed}/6, verified paraphrases at rank one {top}/6");
    http.stop().await;
    assert_eq!(extracted, 6);
    assert_eq!(attributed, 6);
}

/// Real HTTP, session permissions, worker and SQLite. Only the extraction
/// endpoint is scripted, so the ranking probe cannot pass via embeddings.
#[tokio::test]
async fn explicit_alias_requires_a_live_receipt_in_the_same_profile() {
    let fixture = Fixture::new(Role::Reader).await;
    let control = fixture.state.control.as_ref().unwrap();
    let owner = control.create_session(&fixture.paul, 180).unwrap();
    let reader = control.create_session(&fixture.laura, 180).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let inputs = [
        (
            "shared",
            "target",
            "Project Brume starts Tuesday.",
            vec!["Brume"],
        ),
        (
            "shared",
            "other",
            "Le robot Brume mesure la pression.",
            vec!["Brume"],
        ),
        (
            "paul",
            "private",
            "Project Brume opens Saturday.",
            vec!["Brume"],
        ),
        (
            "shared",
            "names",
            "Le projet Brume est aussi appelé Nimbus.",
            vec!["Brume", "Nimbus"],
        ),
        (
            "shared",
            "names",
            "Project Brume is also known as Cirrus.",
            vec!["Brume", "Cirrus"],
        ),
        (
            "shared",
            "names",
            "Project Brume opens tomorrow.",
            vec!["Brume"],
        ),
    ];
    let model = Model::spawn(inputs.iter().map(|(_,_,_,names)| {
        json!({"claims":[{"quote":1,"kind":"observation","status":"confirmed","group":null,"entities":names}]}).to_string()
    }).collect());
    let http = Http::start(
        fixture
            .state
            .clone()
            .with_memory_sandbox(
                dir.path(),
                BINDINGS,
                OpenAiExtractor::new(&model.url, "synthetic").unwrap(),
                None,
            )
            .unwrap(),
    )
    .await;
    let mut receipts: Vec<Value> = vec![];
    for (i, (dest, key, quote, _)) in inputs.iter().enumerate() {
        let mut args = json!({"destination":dest,"messageId":key,"text":quote});
        if i >= 4 {
            args["parent"] = receipts.last().unwrap().clone();
        }
        let receipt = http.call(&owner, "capture", args).await;
        receipts.push(structured(&receipt)["source"].clone());
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let r = http
                    .call(&owner, "memory_status", json!({"destination":dest}))
                    .await;
                let state = structured(&r);
                assert_eq!(state["exhausted"], 0);
                if state["leased"] == 0 && state["queued"] == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .unwrap();
        model.assert_delta("user", quote);
        if i == 2 || i >= 4 {
            let r = http
                .call(&reader, "recall", json!({"query":"Nimbus"}))
                .await;
            assert_eq!(structured(&r)["facts"], json!([]));
        }
        if i == 3 || i == 4 {
            let q = if i == 3 { "Nimbus" } else { "Cirrus" };
            for session in [&owner, &reader] {
                let r = http.call(session, "recall", json!({"query":q})).await;
                let hits = structured(&r)["facts"].as_array().unwrap();
                assert_eq!(hits.len(), 2, "{hits:?}");
                let target = hits.iter().find(|f| f["value"] == inputs[0].2).unwrap();
                assert_eq!(target["sources"], json!([receipts[0]]));
                assert_eq!(target["aliasEvidence"]["source"], receipts[i]);
                assert_eq!(target["aliasEvidence"]["value"], *quote);
                assert_eq!(target["aliasEvidence"]["by"], "user");
                assert_eq!(target["by"], "user");
                assert_eq!(target["vaultId"], BINDINGS[2].1);
                assert!(hits.iter().any(|f| f["sources"] == json!([receipts[i]])));
            }
        }
        if i == 3 {
            control.revoke("laura", "shared").unwrap();
            let r = http
                .call(&reader, "recall", json!({"query":"Nimbus"}))
                .await;
            assert_eq!(structured(&r)["facts"], json!([]));
            control
                .grant("laura", "shared", Role::Reader, &["shared".into()])
                .unwrap();
        }
    }
    let r = http
        .call(&reader, "recall", json!({"query":"Cirrus"}))
        .await;
    assert_eq!(structured(&r)["facts"], json!([]));
    http.stop().await;
    model.close();
}

const CAUSAL: &str =
    "The fuse blew. The conveyor stopped. The conveyor stopped because the fuse blew.";
const SEQUENCE: &str = "La sirène retentit. La porte se ferme ensuite.";

#[tokio::test]
async fn causal_receipts_through_authenticated_mcp() {
    let claim = |n: usize| json!({"quote":n,"kind":"observation","status":"confirmed","group":null,"entities":[]});
    let linked =
        json!({"claims":[claim(1),claim(2),claim(3)],"causes":[{"cause":1,"effect":2,"proof":3}]})
            .to_string();
    let sequence = json!({"claims":[claim(1),claim(2)],"causes":[]}).to_string();
    let model = Model::spawn(vec![linked, sequence.clone(), sequence]);
    causal_probe(OpenAiExtractor::new(&model.url, "synthetic").unwrap()).await;
    for text in [CAUSAL, SEQUENCE, SEQUENCE] {
        let numbered = text
            .split_inclusive('.')
            .enumerate()
            .map(|(i, part)| format!("{}. {}", i + 1, part.trim()))
            .collect::<Vec<_>>()
            .join("\n");
        model.assert_delta("user", numbered.strip_prefix("1. ").unwrap());
    }
    model.close();
}

#[tokio::test]
#[ignore = "requires a dedicated synthetic loopback extractor with causal schema"]
async fn live_causal_receipts_through_authenticated_mcp() {
    let endpoint = std::env::var("MEMORY_TRIAL_MODEL_URL").unwrap();
    let name = std::env::var("MEMORY_TRIAL_MODEL_NAME").unwrap();
    causal_probe(OpenAiExtractor::new(&endpoint, &name).unwrap()).await;
}

async fn causal_probe(extractor: OpenAiExtractor) {
    let fixture = Fixture::new(Role::Reader).await;
    let control = fixture.state.control.as_ref().unwrap();
    let owner = control.create_session(&fixture.paul, 180).unwrap();
    let reader = control.create_session(&fixture.laura, 180).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let http = Http::start(
        fixture
            .state
            .clone()
            .with_memory_sandbox(dir.path(), BINDINGS, extractor.with_causal_links(), None)
            .unwrap(),
    )
    .await;
    let mut parent = Value::Null;
    for (i, (key, text)) in [
        ("report", CAUSAL),
        ("clock", SEQUENCE),
        ("report", SEQUENCE),
    ]
    .into_iter()
    .enumerate()
    {
        let mut args = json!({"destination":"shared","messageId":key,"text":text});
        if i == 2 {
            args["parent"] = parent.clone()
        }
        let result = http.call(&owner, "capture", args).await;
        let receipt = structured(&result)["source"].clone();
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let r = http
                    .call(&owner, "memory_status", json!({"destination":"shared"}))
                    .await;
                let state = structured(&r);
                assert_eq!(state["exhausted"], 0, "projection refused");
                if state["leased"] == 0 && state["queued"] == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        let reply = http
            .call(
                &reader,
                "recall",
                json!({"query":"fuse conveyor sirène porte"}),
            )
            .await;
        let hits = structured(&reply)["facts"].as_array().unwrap();
        let local: Vec<_> = hits
            .iter()
            .filter(|h| h["sources"] == json!([receipt]))
            .collect();
        assert_eq!(local.len(), if i == 0 { 3 } else { 2 }, "{hits:?}");
        for hit in &local {
            assert_eq!(hit["by"], "user");
            assert_eq!(hit["status"], "confirmed");
            assert!(text.contains(hit["value"].as_str().unwrap()));
        }
        let edges: Vec<_> = local
            .iter()
            .filter(|h| h.get("causalLink").is_some())
            .collect();
        if i == 0 {
            parent = receipt;
            assert_eq!(edges.len(), 1, "{hits:?}");
            let proof = edges[0];
            assert_eq!(
                proof["value"],
                "The conveyor stopped because the fuse blew."
            );
            for (key, span) in [
                ("causeId", "The fuse blew."),
                ("effectId", "The conveyor stopped."),
            ] {
                assert!(local
                    .iter()
                    .any(|h| h["id"] == proof["causalLink"][key] && h["value"] == span));
            }
            control.revoke("laura", "shared").unwrap();
            let denied = http.call(&reader, "recall", json!({"query":"fuse"})).await;
            assert_eq!(structured(&denied)["facts"], json!([]));
            control
                .grant("laura", "shared", Role::Reader, &["shared".into()])
                .unwrap();
        } else {
            assert!(edges.is_empty());
            if i == 2 {
                let r = http
                    .call(&reader, "recall", json!({"query":"conveyor"}))
                    .await;
                assert_eq!(structured(&r)["facts"], json!([]));
            }
        }
    }
    http.stop().await;
}

#[path = "native_preferences.rs"]
mod preferences;

#[path = "native_proposal_probe.rs"]
mod native_proposal_probe;

#[path = "native_citations.rs"]
mod citations;
