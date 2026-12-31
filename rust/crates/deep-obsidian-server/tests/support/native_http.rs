//! Synthetic POSTs through the service router, including the control-session
//! middleware. No real vault, persistent service or client history is used.
#[path = "../../../deep-obsidian-memory/tests/support/trial_model.rs"]
mod trial_model;

use super::{denied, structured, AppState, Fixture, Role};
use deep_obsidian_memory::{OpenAiExtractor, Source};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{json, Value};
use std::time::Duration;
use trial_model::Model;

const BINDINGS: &[(&str, &str)] = &[("paul", "v1"), ("laura", "v2"), ("shared", "v3")];
const PRIVATE: &str = "Launch on Friday";
const SHARED: &str = "Launch on Monday";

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
        assert!(!response.to_string().contains("Did it ship?"));
        result["facts"].clone()
    }

    async fn capture(
        &self,
        session: &SecretString,
        destination: &str,
        id: &str,
        quote: &str,
    ) -> Source {
        let text = format!("{quote}. Did it ship?");
        let response = self
            .call(
                session,
                "capture",
                json!({"destination":destination,"messageId":id,"text":text}),
            )
            .await;
        let source: Source =
            serde_json::from_value(structured(&response)["source"].clone()).unwrap();
        assert!(!source.source_id.is_empty() && !source.revision.is_empty());
        assert!(!response.to_string().contains(quote));
        // Capture is a durable acknowledgement. Never drive the worker directly.
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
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
    let mock = live
        .is_none()
        .then(|| Model::spawn(vec![response(PRIVATE), response(SHARED)]));
    let extractor = live
        .unwrap_or_else(|| OpenAiExtractor::new(&mock.as_ref().unwrap().url, "synthetic").unwrap());
    let start = || {
        fixture
            .state
            .clone()
            .with_memory_sandbox(state.path(), BINDINGS, extractor.clone(), None)
            .unwrap()
    };
    let http = Http::start(start()).await;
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
    if let Some(model) = &mock {
        model.assert_delta("user", &format!("{PRIVATE}. Did it ship?"));
        model.assert_idle();
    }
    let shared = http.capture(&owner, "shared", "shared-1", SHARED).await;
    assert_ne!(private, shared);
    if let Some(model) = &mock {
        model.assert_delta("user", &format!("{SHARED}. Did it ship?"));
    }
    let both = [("v1", PRIVATE, &private), ("v3", SHARED, &shared)];
    let common = [("v3", SHARED, &shared)];
    assert_facts(&http.recall(&owner).await, &both);
    let visible = http.recall(&member).await;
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
