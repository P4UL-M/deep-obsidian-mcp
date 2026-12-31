//! Validate a durable job across process lifetimes and independent authors
//! sharing a profile. No model is reachable from the input or search path.
use deep_obsidian_memory::{
    ledger::{Approved, Error, Segment, Speaker, Validity},
    FactProvider, NativeMemory, OpenAiExtractor, Outcome, Query, VaultId,
};
use serde_json::json;
#[path = "support/trial_model.rs"]
mod trial_model;
use trial_model::Model;

const TEXT: &str = "I prefer tea.";
fn segment(vault: &VaultId, key: u8) -> Segment<'_> {
    Segment {
        destination: vault,
        message_key: [key; 16],
        revision_key: [key; 16],
        parent: None,
        speaker: Speaker::User,
        observed_at: 20,
        excerpt: Approved::select(TEXT, 0..TEXT.len(), &[]).unwrap(),
    }
}
fn query(valid_at: i64) -> Query {
    Query {
        query: "tea".into(),
        project_id: Some("kiosk".into()),
        known_at: i64::MAX,
        valid_at,
    }
}
fn permit(vault: &VaultId, actor: &str) -> bool {
    vault.0 == "common" && matches!(actor, "a" | "b")
}

#[tokio::test]
async fn restarted_workers_commit_each_support_once_and_keep_users_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let vault = VaultId("common".into());
    let store = NativeMemory::open(dir.path()).unwrap();
    let claim=json!({"claims":[{"quote":1,"kind":"preference","status":"confirmed","group":null,"entities":[]}]}).to_string();
    let model = Model::spawn(vec![claim; 3]);
    let extractor = OpenAiExtractor::new(&model.url, "local").unwrap();
    let valid = Validity {
        from: Some(10),
        until: Some(30),
    };
    let project = Some("kiosk");
    let mut receipts = Vec::new();
    for (actor, key) in [("a", 1), ("a", 2), ("b", 1)] {
        let receipt = store
            .retain_dated(actor, segment(&vault, key), project, valid, permit)
            .unwrap();
        assert_eq!(
            store
                .retain_dated(actor, segment(&vault, key), project, valid, permit)
                .unwrap(),
            receipt
        );
        receipts.push(receipt);
    }
    assert_eq!(
        store.retain("a", segment(&vault, 1), project, permit),
        Err(Error::Conflict)
    );
    assert_eq!(store.progress(&vault, "a", permit).unwrap().queued, 2);
    assert!(store
        .recall(&vault, &query(10), 12)
        .await
        .unwrap()
        .facts
        .is_empty());
    model.assert_idle();
    drop(store);
    let store = NativeMemory::open(dir.path()).unwrap();
    for actor in ["a", "b", "a"] {
        let worker = store.clone();
        let profile = vault.clone();
        let model_client = extractor.clone();
        let outcome = tokio::spawn(async move {
            worker
                .work_one(&profile, actor, &model_client, permit)
                .await
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(outcome, Outcome::Indexed(1));
        model.assert_delta("user", TEXT);
    }
    assert_eq!(store.progress(&vault, "a", permit).unwrap().committed, 2);
    // A provider outage at query time must not hide a successful local
    // keyword match or misrepresent the result as complete.
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/embeddings", socket.local_addr().unwrap());
    drop(socket);
    let fallback = store
        .clone()
        .with_encoder(deep_obsidian_memory::Encoder::new(&endpoint, "absent").unwrap());
    let partial = fallback.recall(&vault, &query(10), 12).await.unwrap();
    assert!(partial.partial);
    assert!(!partial.facts.is_empty());
    assert_eq!(
        store
            .work_one(&vault, "a", &extractor, permit)
            .await
            .unwrap(),
        Outcome::Idle
    );
    for valid_at in [9, 30] {
        assert!(store
            .recall(&vault, &query(valid_at), 12)
            .await
            .unwrap()
            .facts
            .is_empty());
    }
    let mut other = query(10);
    other.project_id = Some("other".into());
    assert!(store
        .recall(&vault, &other, 12)
        .await
        .unwrap()
        .facts
        .is_empty());
    let page = store.recall(&vault, &query(10), 12).await.unwrap();
    assert_eq!(page.facts.len(), 2);
    assert!(page.facts.iter().any(|f| f.sources == receipts[2..]));
    let preference = page.facts.iter().find(|f| f.sources.len() == 2).unwrap();
    assert_eq!(preference.time.valid_from, Some(10));
    assert_eq!(preference.time.valid_until, Some(30));
    assert!(preference.time.recorded_at > 30);
    assert!(preference.sources.iter().all(|s| receipts[..2].contains(s)));
    store.forget(&vault, "a", &receipts[0], permit).unwrap();
    drop(store);
    let reopened = NativeMemory::open(dir.path()).unwrap();
    let page = reopened.recall(&vault, &query(29), 12).await.unwrap();
    assert_eq!(page.facts.len(), 2);
    assert!(page
        .facts
        .iter()
        .all(|f| f.sources.len() == 1 && !f.sources.contains(&receipts[0])));
    model.assert_idle();
    model.close();
}

#[tokio::test]
async fn stale_or_revoked_projection_cannot_publish_after_dispatch() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let vault = VaultId("common".into());
    let store = NativeMemory::open(dir.path()).unwrap();
    let claim=json!({"claims":[{"quote":1,"kind":"preference","status":"confirmed","group":null,"entities":[]}]}).to_string();
    let model = Model::spawn(vec![claim; 2]);
    let extractor = OpenAiExtractor::new(&model.url, "local").unwrap();
    let first = store.retain("a", segment(&vault, 1), None, permit).unwrap();
    let n = AtomicUsize::new(0);
    // The fourth policy observation is the one after extraction. Simulate
    // erasure by a second authorized handle while SQLite has no worker lock.
    let outcome = store
        .work_one(&vault, "a", &extractor, |v, a| {
            if n.fetch_add(1, Ordering::SeqCst) == 3 {
                store.forget(&vault, "a", &first, permit).unwrap();
            }
            permit(v, a)
        })
        .await;
    assert_eq!(outcome, Err(Error::Stale));
    model.assert_delta("user", TEXT);
    store.retain("a", segment(&vault, 2), None, permit).unwrap();
    let n = AtomicUsize::new(0);
    // Revoke between the pre-commit authorization and atomic commit.
    let outcome = store
        .work_one(&vault, "a", &extractor, |_, _| {
            n.fetch_add(1, Ordering::SeqCst) < 5
        })
        .await;
    assert_eq!(outcome, Err(Error::Unavailable));
    model.assert_delta("user", TEXT);
    assert_eq!(store.progress(&vault, "a", permit).unwrap().committed, 0);
    assert!(store
        .recall(&vault, &query(10), 12)
        .await
        .unwrap()
        .facts
        .is_empty());
    model.assert_idle();
    model.close();
}
