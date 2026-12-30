//! Run explicitly against a new, disposable Hindsight 1.3.2 instance in chunk mode:
//! HINDSIGHT_TRIAL_PORT=PORT cargo test -p deep-obsidian-memory --test real_wire -- --ignored
//! The Python probe tears down its synthetic bank before replay. No tape touches disk.

use async_trait::async_trait;
use deep_obsidian_memory::provider::*;
use deep_obsidian_memory::*;
use serde::Deserialize;
use serde_json::Value;
use std::collections::VecDeque;
use std::process::Command;
use std::sync::Mutex;

#[derive(Deserialize)]
struct Capture {
    vault: String,
    revision: String,
    frames: VecDeque<Frame>,
}

#[derive(Deserialize)]
struct Frame {
    method: String,
    path: String,
    body: Option<Value>,
    response: Value,
}

struct Replay(Mutex<VecDeque<Frame>>);

#[async_trait]
impl Transport for Replay {
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Unavailable> {
        let frame = self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request");
        assert_eq!(frame.method, format!("{method:?}").to_uppercase());
        assert_eq!(frame.path, path);
        assert_eq!(frame.body, body);
        Ok(frame.response)
    }
}

struct Witness {
    unit_id: String,
    kind: String,
    fact: Fact,
}

const APPROVED: &str = "The lead confirms Friday for the Comet release.";

impl VerifiedFacts for Witness {
    fn resolve(&self, vault: &VaultId, unit: &Unit) -> Option<Fact> {
        (vault == &self.fact.vault_id
            && unit.document_id == self.fact.sources[0].revision
            && unit.id == self.unit_id
            && unit.text == APPROVED
            && unit.kind == self.kind)
            .then(|| self.fact.clone())
    }
}

#[tokio::test]
#[ignore = "requires an explicitly provisioned disposable loopback instance, see module docs"]
async fn real_wire() {
    let port = std::env::var("HINDSIGHT_TRIAL_PORT").expect("set HINDSIGHT_TRIAL_PORT");
    let output = Command::new("python3")
        .env_clear()
        .args(["-I", "-B", "../../../scripts/memory-trial/wire.py", &port])
        .output()
        .expect("start isolated synthetic capture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let capture: Capture = serde_json::from_slice(&output.stdout).expect("parse synthetic traffic");
    let vault = VaultId(capture.vault);
    let source = Source {
        source_id: "approved-turn".into(),
        revision: capture.revision,
    };
    let mut provider = Hindsight {
        transport: Replay(Mutex::new(capture.frames)),
        mappings: Witness {
            unit_id: String::new(),
            kind: String::new(),
            fact: Fact {
                id: "local-decision".into(),
                vault_id: vault.clone(),
                kind: Kind::Decision,
                value: "Release on Friday".into(),
                by: "lead".into(),
                status: Status::Confirmed,
                sources: vec![source.clone()],
                project_id: None,
                conflict_group: None,
                time: Timeline {
                    recorded_at: 10,
                    recorded_until: Some(30),
                    ..Default::default()
                },
            },
        },
    };
    let segment = Segment {
        source: &source,
        text: APPROVED,
        speaker: "lead",
    };
    provider.retain(&vault, &segment).await.unwrap();
    loop {
        match provider.outcome(&vault, &source).await.unwrap() {
            Outcome::Pending => continue,
            Outcome::Completed => break,
            status => panic!("unexpected retain status: {status:?}"),
        }
    }
    let units = provider.candidates(&vault, &source).await.unwrap();
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].text, APPROVED);
    assert!(matches!(units[0].kind.as_str(), "world" | "experience"));
    provider.mappings.kind = units[0].kind.clone();
    provider.mappings.unit_id = units[0].id.clone();

    let query = Query {
        query: "When did the lead schedule the Comet release?".into(),
        known_at: 20,
        valid_at: 20,
        project_id: None,
    };
    let page = provider.recall(&vault, &query, 16).await.unwrap();
    assert!(page.partial);
    assert_eq!(page.facts, vec![provider.mappings.fact.clone()]);
    assert!(!serde_json::to_string(&page.facts)
        .unwrap()
        .contains(APPROVED));
    provider.erase(&vault, &source).await.unwrap();
    assert!(provider
        .candidates(&vault, &source)
        .await
        .unwrap()
        .is_empty());
    assert!(provider
        .recall(&vault, &query, 16)
        .await
        .unwrap()
        .facts
        .is_empty());
    assert!(provider.transport.0.lock().unwrap().is_empty());
}
