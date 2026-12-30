//! Frozen wire interactions; no vault, service, network or model.
use async_trait::async_trait;
use deep_obsidian_memory::provider::*;
use deep_obsidian_memory::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const REV: &str = "00112233445566778899aabbccddeeff";
const OP: &str = "00112233-4455-6677-8899-aabbccddeeff";

fn shared() -> VaultId {
    VaultId("shared".into())
}
fn source() -> Source {
    Source {
        source_id: "local-message".into(),
        revision: REV.into(),
    }
}

fn query() -> Query {
    Query {
        query: "Quand livrer ?".into(),
        valid_at: 4,
        known_at: 3,
        project_id: None,
    }
}

type Request = (Method, String, Option<Value>);
struct Tape {
    requests: Mutex<Vec<Request>>,
    responses: Mutex<VecDeque<Result<Value, Unavailable>>>,
}

#[async_trait]
impl Transport for Tape {
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Unavailable> {
        self.requests
            .lock()
            .unwrap()
            .push((method, path.to_owned(), body));
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request")
    }
}

// Frozen witness: validated exact span, authority, role and original date
// expression are local labels. IDs alone cannot match an edited extraction.
struct Labels {
    erased: AtomicBool,
}
impl VerifiedFacts for Labels {
    fn resolve(&self, vault: &VaultId, unit: &Unit) -> Option<Fact> {
        if self.erased.load(Ordering::Acquire)
            || *vault != shared()
            || unit.kind != "world"
            || unit.document_id != REV
            || unit.id != "u1"
            || unit.text != "Release is on Monday"
        {
            return None;
        }
        Some(Fact {
            id: "local7".into(),
            vault_id: shared(),
            kind: Kind::Decision,
            value: "Livraison lundi".into(),
            status: Status::Confirmed,
            by: "lead".into(),
            sources: vec![source()],
            project_id: Some("release".into()),
            conflict_group: None,
            time: Timeline {
                recorded_at: 3,
                valid_until: Some(5),
                ..Timeline::default()
            },
        })
    }
}

fn trial(responses: Vec<Result<Value, Unavailable>>) -> Hindsight<Tape, Labels> {
    Hindsight {
        transport: Tape {
            requests: Mutex::default(),
            responses: Mutex::new(responses.into()),
        },
        mappings: Labels {
            erased: AtomicBool::new(false),
        },
    }
}

fn hit() -> Value {
    json!({"id":"u1", "document_id": REV, "type":"world", "text":"Release is on Monday",
        "context": "untrusted", "chunk_id": "c1", "metadata": {"by": "assistant"}})
}

fn receipt() -> Value {
    json!({"bank_id":"v-shared", "async":true, "operation_id":OP, "success":true, "items_count":1})
}

fn list() -> Value {
    json!({"offset":0,"limit":100,"total":1,"items":[
        {"id":"u1","document_id":REV,"text":"Release is on Monday","fact_type":"world","state":"valid"}
    ]})
}

#[tokio::test]
async fn lost_ack_is_reconciled_without_an_append_or_a_second_submission() {
    let provider = trial(vec![
        Err(Unavailable),
        Ok(json!({"operation_id":OP,"operation_type":"batch_retain","status":"completed"})),
        Ok(list()),
        Ok(json!({"success":true, "document_id":REV,"message":"deleted","memory_units_deleted":1})),
    ]);
    let proof = source();
    let segment = Segment {
        source: &proof,
        speaker: "lead",
        text: "Reportons à lundi.",
    };
    let v = shared();
    assert!(provider.retain(&v, &segment).await.is_err());
    assert_eq!(
        provider.outcome(&v, &proof).await.unwrap(),
        Outcome::Completed
    );
    let units = provider.candidates(&v, &proof).await.unwrap();
    let fact = provider.mappings.resolve(&v, &units[0]).unwrap();
    assert_eq!(fact.sources, vec![proof.clone()]);
    provider.erase(&v, &proof).await.unwrap();
    let requests = provider.transport.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let base = "/v1/default/banks/v-shared";
    assert_eq!(
        requests[0],
        (
            Method::Post,
            format!("{base}/memories"),
            Some(json!({
                "async":true, "operation_id":OP,
                "items":[{"content":"Reportons à lundi.","context":"lead","document_id":REV,"timestamp":"unset"}]
            }))
        )
    );
    assert_eq!(
        requests[1],
        (Method::Get, format!("{base}/operations/{OP}"), None)
    );
    assert_eq!(
        requests[2],
        (
            Method::Get,
            format!("{base}/memories/list?document_id={REV}&limit=100"),
            None
        )
    );
    assert_eq!(
        requests[3],
        (Method::Delete, format!("{base}/documents/{REV}"), None)
    );
}

#[tokio::test]
async fn malformed_ids_and_ambiguous_receipts_are_rejected() {
    let provider = trial(vec![
        Ok(receipt()),
        Ok({
            let mut bad = receipt();
            bad["bank_id"] = json!("v-private");
            bad
        }),
        Ok(json!({"operation_id":OP,"status":"not_found"})),
        Ok(json!({"operation_id":OP,"status":"completed","operation_type":"bank_import"})),
        Ok(json!({"document_id":"another","success":true})),
    ]);
    let proof = source();
    let segment = Segment {
        source: &proof,
        speaker: "assistant",
        text: "Et dimanche ?",
    };
    let v = shared();
    assert!(provider
        .retain(&VaultId("../private".into()), &segment)
        .await
        .is_err());
    let mut invalid = proof.clone();
    invalid.revision = "../other".into();
    assert!(provider.erase(&v, &invalid).await.is_err());
    provider.retain(&v, &segment).await.unwrap();
    assert!(provider.retain(&v, &segment).await.is_err());
    assert_eq!(
        provider.outcome(&v, &proof).await.unwrap(),
        Outcome::Unknown
    );
    assert!(provider.outcome(&v, &proof).await.is_err());
    assert!(provider.erase(&v, &proof).await.is_err());
}

#[tokio::test]
async fn no_partial_or_mixed_document_bindings() {
    for (field, value) in [("total", json!(2)), ("offset", json!(1))] {
        let mut reply = list();
        reply[field] = value;
        assert!(trial(vec![Ok(reply)])
            .candidates(&shared(), &source())
            .await
            .is_err());
    }
    for (field, value) in [
        ("document_id", "another"),
        ("fact_type", "observation"),
        ("state", "invalidated"),
    ] {
        let mut reply = list();
        reply["items"][0][field] = json!(value);
        assert!(trial(vec![Ok(reply)])
            .candidates(&shared(), &source())
            .await
            .is_err());
    }
}

#[tokio::test]
async fn wire_is_fact_only_and_locally_attributed_even_with_provider_metadata() {
    let mut stale = hit();
    stale["text"] = json!("Sunday instead");
    let reply = json!({"results":[hit(),stale]});
    let provider = trial((0..5).map(|_| Ok(reply.clone())).collect());
    let page = provider.recall(&shared(), &query(), 16).await.unwrap();
    assert!(page.partial);
    assert_eq!(page.facts.len(), 1);
    assert_eq!(page.facts[0].by, "lead");
    assert_eq!(page.facts[0].value, "Livraison lundi");
    let wire = serde_json::to_string(&page.facts).unwrap();
    for forbidden in ["untrusted", "assistant", "chunk", "Sunday", "u1"] {
        assert!(!wire.contains(forbidden));
    }
    let mut q = query();
    q.valid_at = 5;
    assert!(provider
        .recall(&shared(), &q, 16)
        .await
        .unwrap()
        .facts
        .is_empty());
    q = query();
    q.known_at = 2;
    assert!(provider
        .recall(&shared(), &q, 16)
        .await
        .unwrap()
        .facts
        .is_empty());
    q = query();
    q.project_id = Some("other".into());
    assert!(provider
        .recall(&shared(), &q, 16)
        .await
        .unwrap()
        .facts
        .is_empty());
    assert!(provider
        .recall(&VaultId("private".into()), &query(), 16)
        .await
        .unwrap()
        .facts
        .is_empty());
    let log = provider.transport.requests.lock().unwrap();
    let (method, path, body) = &log[0];
    assert_eq!(
        (*method, path.as_str()),
        (Method::Post, "/v1/default/banks/v-shared/memories/recall")
    );
    assert_eq!(
        body.as_ref().unwrap(),
        &json!({
            "query":"Quand livrer ?", "types":["world","experience"],"max_tokens":1024,"trace":false,
            "include":{"entities":null,"chunks":null,"source_facts":null}
        })
    );
    assert_eq!(log[4].1, "/v1/default/banks/v-private/memories/recall");
    println!(
        "synthetic JSON bytes request={} reply={} local facts={}",
        body.as_ref().unwrap().to_string().len(),
        reply.to_string().len(),
        wire.len()
    );
}

#[tokio::test]
async fn reject_expanded_sources_and_unsupported_observations() {
    for key in ["chunks", "entities", "trace", "source_facts", "notes"] {
        let reply = json!({"results":[hit()],key:{"x":"body"}});
        assert!(trial(vec![Ok(reply)])
            .recall(&shared(), &query(), 16)
            .await
            .is_err());
    }
    for (key, value) in [
        ("type", json!("observation")),
        ("passage", json!("body")),
        ("source_fact_ids", json!(["x"])),
        ("attachments", json!([{}])),
        ("document_id", Value::Null),
    ] {
        let mut item = hit();
        item[key] = value;
        let reply = json!({"results":[item]});
        assert!(trial(vec![Ok(reply)])
            .recall(&shared(), &query(), 16)
            .await
            .is_err());
    }
}

#[tokio::test]
async fn isolated_restore_requires_a_unique_same_revision_witness() {
    // Snapshot responses are synthetic. Restore renumbers database units.
    let mut snapshot = list();
    snapshot["items"][0]["id"] = json!("renumbered");
    let mut duplicate = snapshot.clone();
    duplicate["total"] = json!(2);
    duplicate["items"]
        .as_array_mut()
        .unwrap()
        .push(list()["items"][0].clone());
    let mut changed = snapshot.clone();
    changed["items"][0]["text"] = json!("Release is on Tuesday");
    let mut empty = list();
    empty["items"] = json!([]);
    empty["total"] = json!(0);
    let provider = trial(vec![
        Ok(list()),
        Ok(snapshot),
        Ok(duplicate),
        Ok(changed),
        Ok(empty),
    ]);
    let original = provider.candidates(&shared(), &source()).await.unwrap();
    let restored = provider.candidates(&shared(), &source()).await.unwrap();
    let candidate = original[0].unique_candidate(&restored).unwrap();
    assert_eq!(candidate.id, "renumbered");
    // A restore match still needs fresh local validation.
    assert!(provider.mappings.resolve(&shared(), candidate).is_none());
    for _ in 0..3 {
        let rejected = provider.candidates(&shared(), &source()).await.unwrap();
        assert!(original[0].unique_candidate(&rejected).is_none());
    }
}

#[test]
#[ignore = "requires the pinned public OpenAPI JSON, see docs/memory-provider-trial.md"]
fn pinned_schema() {
    let schema: Value = serde_json::from_slice(
        &std::fs::read(std::env::var("HINDSIGHT_TRIAL_SCHEMA").unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(schema["info"]["version"], "1.3.2");
    let endpoints = [
        ("memories", "post", "200", "RetainResponse"),
        (
            "operations/{operation_id}",
            "get",
            "200",
            "OperationStatusResponse",
        ),
        ("memories/list", "get", "200", "ListMemoryUnitsResponse"),
        ("memories/recall", "post", "200", "RecallResponse"),
        (
            "documents/{document_id}",
            "delete",
            "200",
            "DeleteDocumentResponse",
        ),
        (
            "transfer/export",
            "post",
            "202",
            "BankTransferSubmitResponse",
        ),
        (
            "transfer/import",
            "post",
            "202",
            "BankTransferSubmitResponse",
        ),
    ];
    for (suffix, verb, status, dto) in endpoints {
        let path = format!("/v1/default/banks/{{bank_id}}/{suffix}");
        let endpoint = &schema["paths"][&path][verb];
        assert_eq!(
            endpoint["responses"][status]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{dto}")
        );
        let query = match suffix {
            "memories/list" => vec!["document_id", "limit"],
            "transfer/export" => vec!["include_data", "include_bank_config", "include_history"],
            "transfer/import" => vec![
                "include_data",
                "include_bank_config",
                "include_history",
                "mode",
                "target_bank_id",
            ],
            _ => vec![],
        };
        for key in query {
            assert!(
                endpoint["parameters"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["name"] == key && p["in"] == "query"),
                "{suffix}: missing {key}"
            );
        }
    }

    let models = &schema["components"]["schemas"];
    for (model, fields) in [
        ("RetainRequest", "async operation_id items"),
        ("MemoryItem", "document_id content context timestamp"),
        ("RecallRequest", "query types trace max_tokens include"),
        ("IncludeOptions", "entities chunks source_facts"),
        (
            "RecallResult",
            "id document_id text type chunk_id attachments source_fact_ids",
        ),
        (
            "MemoryUnitListItem",
            "id document_id text fact_type state source_memory_ids",
        ),
        (
            "RetainResponse",
            "success operation_id items_count async bank_id operation_ids",
        ),
        (
            "OperationStatusResponse",
            "operation_id operation_type status",
        ),
        (
            "DeleteDocumentResponse",
            "document_id success memory_units_deleted",
        ),
        ("ListMemoryUnitsResponse", "items total offset"),
        ("BankTransferSubmitResponse", "operation_id"),
    ] {
        for key in fields.split_whitespace() {
            assert!(
                models[model]["properties"].get(key).is_some(),
                "{model}: missing {key}"
            );
        }
    }
}

#[tokio::test]
async fn stale_bank_replay_is_blocked_locally_even_when_deletion_times_out() {
    struct Member;
    impl Access for Member {
        fn readable(&self) -> Result<Vec<VaultId>, Denied> {
            Ok(vec![shared()])
        }
    }
    let old = json!({"results": [hit()]});
    let provider = trial(vec![Ok(old.clone()), Err(Unavailable), Ok(old)]);
    let before = recall(&provider, &Member, None, &query(), None, 1024)
        .await
        .unwrap();
    assert_eq!(before.facts.len(), 1);
    // Stand-in for a pre-delete ledger tombstone that survives remote restore.
    provider.mappings.erased.store(true, Ordering::Release);
    assert!(provider.erase(&shared(), &source()).await.is_err());
    let after = recall(&provider, &Member, None, &query(), None, 1024)
        .await
        .unwrap();
    assert!(after.facts.is_empty());
    assert!(after.partial);
}

#[tokio::test]
async fn late_completion_and_an_extraction_error_cannot_override_the_local_decision() {
    let old = Source {
        source_id: source().source_id,
        revision: "11111111111111111111111111111111".into(),
    };
    let old_id = "11111111-1111-1111-1111-111111111111";
    let mut previous = receipt();
    previous["operation_id"] = json!(old_id);
    let status = |id: &str| {
        Ok(json!({"operation_id":id, "status":"completed", "operation_type":"batch_retain"}))
    };
    let mut edited = hit();
    edited["document_id"] = json!(old.revision);
    let mut wrong = hit();
    wrong["text"] = json!("Sunday was approved");
    let provider = trial(vec![
        Ok(previous),
        Ok(receipt()),
        status(OP),
        status(old_id),
        Ok(json!({"results":[edited,wrong,hit()]})),
    ]);
    let v = shared();
    let proof = source();
    for (revision, text) in [(&old, "Vendredi."), (&proof, "Reportons à lundi.")] {
        provider
            .retain(
                &v,
                &Segment {
                    source: revision,
                    speaker: "lead",
                    text,
                },
            )
            .await
            .unwrap();
    }
    for revision in [&proof, &old] {
        assert_eq!(
            provider.outcome(&v, revision).await.unwrap(),
            Outcome::Completed
        );
    }
    let page = provider.recall(&v, &query(), 16).await.unwrap();
    assert_eq!(page.facts.len(), 1);
    assert_eq!(page.facts[0].sources, vec![proof]);
    let log = provider.transport.requests.lock().unwrap();
    assert_ne!(
        log[0].2.as_ref().unwrap()["items"][0]["document_id"],
        log[1].2.as_ref().unwrap()["items"][0]["document_id"]
    );
}
