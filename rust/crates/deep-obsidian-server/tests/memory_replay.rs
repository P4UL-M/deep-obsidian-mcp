//! Repeat the same task against the same indexed note and frozen fact.
//! Only the follow-up uses MCP. Recall and the prevalidated binding are
//! offline. This measures discovery calls and JSON bytes on a single case,
//! not model tokens, extraction quality or the safety of a live reference.
use std::fs;

use async_trait::async_trait;
use deep_obsidian_core::hash::content_hash;
use deep_obsidian_memory::*;
use deep_obsidian_server::mcp::{handle_request, AppState};
use deep_obsidian_server::mounts::MountBackends;
use deep_obsidian_server::normalize_service_config;
use deep_obsidian_server::protocol::JsonRpcRequest;
use deep_obsidian_server::runtime::MountRuntimes;
use deep_obsidian_types::{AutoReindexConfigInput, FreshnessLevel, ServiceConfigInput};
use serde_json::{json, Value};

const NOTE: &str = "# Release\n\nOld schedule: Friday.\n\n## Migration\n\nRun `migrate --check`.\n";
const PATH: &str = "Release.md";

async fn fixture(root: &std::path::Path) -> AppState {
    let vault = root.join("notes");
    fs::create_dir(&vault).unwrap();
    fs::write(vault.join(PATH), NOTE).unwrap();
    let config = normalize_service_config(ServiceConfigInput {
        vault_path: Some(vault),
        index_dir: Some(root.join("index")),
        freshness: Some(FreshnessLevel::Disabled),
        auto_reindex: Some(AutoReindexConfigInput {
            enabled: Some(false),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    let mounts = MountBackends::build(&config);
    let (runtimes, _) = MountRuntimes::bootstrap(&config, &mounts).await.unwrap();
    AppState::with_backends(config, runtimes, &mounts)
}

struct Frozen;

impl Access for Frozen {
    fn readable(&self) -> Result<Vec<VaultId>, Denied> {
        Ok(vec![VaultId("shared".into())])
    }
}

#[async_trait]
impl FactProvider for Frozen {
    async fn recall(&self, vault: &VaultId, _: &Query, _: usize) -> Result<Page, Unavailable> {
        assert_eq!(vault.0, "shared");
        Ok(Page {
            facts: vec![Fact {
                id: "d2".into(),
                vault_id: vault.clone(),
                kind: Kind::Decision,
                value: "Release on Monday".into(),
                status: Status::Confirmed,
                by: "lead".into(),
                causal_link: None,
                alias_evidence: None,
                citation: None,
                contributor_ref: None,
                preference: None,
                sources: vec![Source {
                    source_id: "t2".into(),
                    revision: "r1".into(),
                }],
                time: Timeline {
                    recorded_at: 30,
                    ..Default::default()
                },
                project_id: None,
                conflict_group: None,
            }],
            partial: false,
        })
    }
}

impl Links for Frozen {
    fn pointer(&self, fact: &Fact) -> Option<NoteRef> {
        Some(NoteRef {
            vault_id: fact.vault_id.clone(),
            handle: "nr41".into(),
            path: PATH.into(),
            anchor: "Migration".into(),
            revision: "n4".into(),
        })
    }
}

#[derive(Default, Debug)]
struct Cost {
    searches: usize,
    reads: usize,
    bytes: usize,
}

impl Cost {
    async fn call(&mut self, state: &AppState, tool: &str, args: Value) -> Value {
        match tool {
            "hybrid_search" => self.searches += 1,
            "read_file" => self.reads += 1,
            _ => panic!("unexpected follow-up {tool}"),
        }
        let request = JsonRpcRequest {
            jsonrpc: Some("2.0".into()),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({"name": tool, "arguments": args}),
        };
        let response = handle_request(state.clone(), request)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(response["result"]["isError"], true, "{response}");
        self.bytes += serde_json::to_vec(&response).unwrap().len();
        response["result"]["structuredContent"].clone()
    }
}

async fn replay(state: &AppState, links: Option<&dyn Links>, budget: usize) -> (Fact, Cost) {
    let query = Query {
        query: "Release migration".into(),
        project_id: None,
        valid_at: 30,
        known_at: 30,
    };
    let reply = recall(&Frozen, &Frozen, links, &query, None, budget)
        .await
        .unwrap();
    let mut cost = Cost {
        bytes: reply.wire_bytes(),
        ..Default::default()
    };
    assert!(cost.bytes <= budget);
    assert_eq!(reply.facts.len(), 1);
    let hit = &reply.facts[0];
    assert_eq!(hit.fact.value, "Release on Monday");
    assert_eq!(hit.fact.status, Status::Confirmed);
    assert_eq!(hit.fact.sources[0].source_id, "t2");
    if links.is_none() {
        assert!(hit.note_refs.is_empty());
    }

    let path = if let Some(pointer) = hit.note_refs.first() {
        assert_eq!(pointer.revision, "n4");
        assert_eq!(pointer.anchor, "Migration");
        pointer.path.clone()
    } else {
        let result = cost
            .call(
                state,
                "hybrid_search",
                json!({
                    "query": query.query, "includeText": false, "limit": 1
                }),
            )
            .await;
        result["matches"][0]["path"].as_str().unwrap().to_owned()
    };
    // Path-based reads are unguarded. Use this frozen fixture's expected
    // path and exact bytes as the oracle before accepting any evidence.
    assert_eq!(path, PATH);
    let note = cost.call(state, "read_file", json!({"path": path})).await;
    assert_eq!(note["path"], PATH);
    assert_eq!(note["hash"], content_hash(NOTE.as_bytes()));
    assert_eq!(note["text"], NOTE);
    assert!(cost.bytes <= 4096 && cost.searches + cost.reads <= 4);
    (hit.fact.clone(), cost)
}

#[tokio::test]
async fn migration_pointer_saves_one_search_and_preserves_the_explicit_read() {
    let root = tempfile::tempdir().unwrap();
    let state = fixture(root.path()).await;

    // At 256 serialized bytes the decision fits alone. Both arms must
    // discover the note. With more room, the pointer saves that call.
    for (budget, expected_searches) in [(256, 1), (1024, 0), (2048, 0)] {
        let (decision, baseline) = replay(&state, None, budget).await;
        let (same, linked) = replay(&state, Some(&Frozen), budget).await;
        eprintln!("budget={budget} baseline={baseline:?} linked={linked:?}");
        assert_eq!(same, decision);
        assert_eq!((baseline.searches, baseline.reads), (1, 1));
        assert_eq!((linked.searches, linked.reads), (expected_searches, 1));
        assert!(linked.bytes <= baseline.bytes);
    }
}
