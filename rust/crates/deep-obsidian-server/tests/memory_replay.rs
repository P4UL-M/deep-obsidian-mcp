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

// One trusted test session. Record a receipt only from a completed note
// request. Route an explicit follow-up through the same dispatcher, verifying
// the returned revision and bytes even when local metadata lags behind.
mod guarded {
    use super::*;
    use deep_obsidian_memory::bindings::*;
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Session<'a> {
        state: &'a AppState,
        call: Call,
        section: Section,
        opens: AtomicUsize,
    }

    fn passage(note: &Value) -> Option<&[u8]> {
        // The entire, unique last section of this fixed synthetic release note.
        let text = note["text"].as_str()?;
        let (prefix, procedure) = text.split_once("## Migration\n\n")?;
        if prefix.contains("## Migration") || procedure.contains('#') {
            return None;
        }
        Some(procedure.as_bytes())
    }

    impl Receipts for Session<'_> {
        fn authenticated(&self, vault: &VaultId, operation: &str) -> Option<Receipt> {
            (*vault == self.section.note.vault_id && self.call.operation == operation).then(|| {
                Receipt {
                    call: self.call.clone(),
                    section: self.section.clone(),
                    outcome: Outcome::Consulted,
                    handle: "frozen-handle".into(),
                }
            })
        }
    }

    impl Metadata for Session<'_> {
        fn current(&self, operation: &str, note: &Identity, anchor: &str) -> Option<Section> {
            (operation == self.call.operation
                && note == &self.section.note
                && anchor == self.section.anchor)
                .then(|| self.section.clone())
        }
    }

    #[async_trait]
    impl Reader for Session<'_> {
        async fn read_section(&self, _: &str, section: &Section) -> Option<Read> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            let result = Cost::default()
                .call(self.state, "read_file", json!({"path":section.path}))
                .await;
            if result["path"] != section.path || result["hash"] != section.revision {
                return None;
            }
            Some(Read {
                section: section.clone(),
                bytes: passage(&result)?.to_vec(),
            })
        }
    }

    #[tokio::test]
    async fn dispatch_observed_read_then_fail_closed_on_a_missed_edit() {
        let root = tempfile::tempdir().unwrap();
        let state = fixture(root.path()).await;
        let observed = Cost::default()
            .call(&state, "read_file", json!({"path":PATH}))
            .await;
        let query = Query {
            query: "Release".into(),
            project_id: None,
            valid_at: 30,
            known_at: 30,
        };
        let response = recall(&Frozen, &Frozen, None, &query, None, 1024)
            .await
            .unwrap();
        let fact = &response.facts[0].fact;
        let call = Call {
            operation: "op1".into(),
            actor: "viewer".into(),
            client: "fixture".into(),
            session: "s1".into(),
            branch: "branch".into(),
            turn: fact.sources[0].clone(),
            call_id: "c1".into(),
        };
        let section = Section {
            note: Identity {
                vault_id: fact.vault_id.clone(),
                mount_generation: 1,
                incarnation: "n1".into(),
            },
            anchor: "Migration".into(),
            path: observed["path"].as_str().unwrap().into(),
            revision: observed["hash"].as_str().unwrap().into(),
            digest: Sha256::digest(passage(&observed).unwrap()).into(),
        };
        let selection = Selection::new(fact, call.clone(), section.clone(), Outcome::Consulted);
        let session = Session {
            state: &state,
            call,
            section,
            opens: AtomicUsize::new(0),
        };
        let mut bindings = Bindings::default();
        bindings.bind(&session, fact, &selection).unwrap();
        let linked = recall(
            &Frozen,
            &Frozen,
            Some(&bindings.view(&session)),
            &query,
            None,
            1024,
        )
        .await
        .unwrap();
        assert_eq!(session.opens.load(Ordering::SeqCst), 0);
        let handle = &linked.facts[0].note_refs[0].handle;
        assert_eq!(
            bindings.follow(&session, handle).await.unwrap(),
            b"Run `migrate --check`.\n"
        );
        fs::write(
            root.path().join("notes").join(PATH),
            NOTE.replace("--check", "--apply"),
        )
        .unwrap();
        assert!(bindings.follow(&session, handle).await.is_none());
        bindings.reconcile(handle, &session.section, Change::Retire);
        assert!(bindings.follow(&session, handle).await.is_none());
        assert_eq!(session.opens.load(Ordering::SeqCst), 2);
        let after = recall(
            &Frozen,
            &Frozen,
            Some(&bindings.view(&session)),
            &query,
            None,
            1024,
        )
        .await
        .unwrap();
        assert_eq!(after, response);
    }
}
