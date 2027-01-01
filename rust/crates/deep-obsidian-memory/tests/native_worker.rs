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

#[tokio::test]
async fn alias_visibility_tracks_time_author_ambiguity_and_physical_erasure() {
    let dir = tempfile::tempdir().unwrap();
    let vault = VaultId("common".into());
    let store = NativeMemory::open(dir.path()).unwrap();
    let inputs = [
        ("a", "Project Atlas starts Monday.", vec!["Atlas"]),
        ("b", "Project Atlas starts Tuesday.", vec!["Atlas"]),
        ("a", "Project Atlas opens Thursday.", vec!["Atlas"]),
        (
            "a",
            "Project Atlas is also known as Orage.",
            vec!["Atlas", "Orage"],
        ),
        (
            "a",
            "Le projet Lune est aussi appelé Orage.",
            vec!["Lune", "Orage"],
        ),
    ];
    let model = Model::spawn(inputs.iter().map(|(_,_,entities)| {
        json!({"claims":[{"quote":1,"kind":"observation","status":"confirmed","group":null,"entities":entities}]}).to_string()
    }).collect());
    let extractor = OpenAiExtractor::new(&model.url, "synthetic").unwrap();
    let lookup = |valid_at| Query {
        query: "Orage".into(),
        project_id: None,
        ..query(valid_at)
    };
    let mut receipts = vec![];
    for (i, (actor, text, _)) in inputs.iter().enumerate() {
        let project = if i == 2 { "other" } else { "kiosk" };
        let bounds = if i == 3 {
            Validity {
                from: Some(10),
                until: Some(30),
            }
        } else {
            Validity::default()
        };
        let mut item = segment(&vault, i as u8 + 1);
        item.excerpt = Approved::select(text, 0..text.len(), &[]).unwrap();
        receipts.push(
            store
                .retain_dated(actor, item, Some(project), bounds, permit)
                .unwrap(),
        );
        store
            .work_one(&vault, actor, &extractor, permit)
            .await
            .unwrap();
        model.assert_delta("user", text);
        if i == 3 {
            for t in [9, 30] {
                assert!(store
                    .recall(&vault, &lookup(t), 12)
                    .await
                    .unwrap()
                    .facts
                    .is_empty());
            }
            let facts = store.recall(&vault, &lookup(10), 12).await.unwrap().facts;
            assert_eq!(facts.len(), 2, "{facts:?}");
            let linked = facts.iter().find(|f| f.alias_evidence.is_some()).unwrap();
            assert_eq!(linked.sources, [receipts[0].clone()]);
            let path = linked.alias_evidence.as_ref().unwrap();
            assert_eq!(path.source, receipts[3]);
            assert_eq!(path.time.valid_until, Some(30));
            let mut earlier = lookup(10);
            earlier.known_at = path.time.recorded_at - 1;
            assert!(store
                .recall(&vault, &earlier, 12)
                .await
                .unwrap()
                .facts
                .is_empty());
        }
    }
    model.close();
    drop(store);
    let store = NativeMemory::open(dir.path()).unwrap();
    let read = async || store.recall(&vault, &lookup(10), 12).await.unwrap().facts;
    let ambiguous = read().await;
    assert_eq!(ambiguous.len(), 2, "only the two literal declarations");
    assert!(ambiguous.iter().all(|f| f.alias_evidence.is_none()));
    store.forget(&vault, "a", &receipts[4], permit).unwrap();
    assert!(read().await.iter().any(|f| f.alias_evidence.is_some()));
    store.forget(&vault, "a", &receipts[3], permit).unwrap();
    assert!(read().await.is_empty());
    let exact = store
        .recall(
            &vault,
            &Query {
                query: "Atlas".into(),
                ..lookup(10)
            },
            12,
        )
        .await
        .unwrap();
    assert_eq!(exact.facts.len(), 3);
    let db = rusqlite::Connection::open(dir.path().join("memory.sqlite")).unwrap();
    let left: i64 = db
        .query_row(
            "SELECT count(*) FROM entity_subjects WHERE alias IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn causal_edge_and_both_endpoints_share_validity_and_erasure() {
    let dir = tempfile::tempdir().unwrap();
    let vault = VaultId("common".into());
    let body="La batterie chauffe. Le capteur redémarre. Le capteur redémarre parce que la batterie chauffe.";
    let unit =
        |k| json!({"quote":k,"kind":"observation","status":"confirmed","group":null,"entities":[]});
    let batch =
        json!({"claims":[unit(1),unit(2),unit(3)],"causes":[{"cause":1,"effect":2,"proof":3}]});
    let model = Model::spawn(vec![batch.to_string()]);
    let extractor = OpenAiExtractor::new(&model.url, "synthetic")
        .unwrap()
        .with_causal_links();
    let store = NativeMemory::open(dir.path()).unwrap();
    let mut entry = segment(&vault, 8);
    entry.excerpt = Approved::select(body, 0..body.len(), &[]).unwrap();
    let ticket = store
        .retain_dated(
            "a",
            entry,
            Some("kiosk"),
            Validity {
                from: Some(40),
                until: Some(80),
            },
            permit,
        )
        .unwrap();
    assert_eq!(
        store
            .work_one(&vault, "a", &extractor, permit)
            .await
            .unwrap(),
        Outcome::Indexed(3)
    );
    let numbered = body
        .split_inclusive('.')
        .enumerate()
        .map(|(i, part)| {
            if i == 0 {
                part.to_owned()
            } else {
                format!("{}. {}", i + 1, part.trim())
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    model.assert_delta("user", &numbered);
    model.close();
    drop(store);
    let store = NativeMemory::open(dir.path()).unwrap();
    let lookup = |valid_at| Query {
        query: "batterie capteur".into(),
        ..query(valid_at)
    };
    for t in [39, 80] {
        assert!(store
            .recall(&vault, &lookup(t), 12)
            .await
            .unwrap()
            .facts
            .is_empty());
    }
    let facts = store.recall(&vault, &lookup(40), 12).await.unwrap().facts;
    assert_eq!(facts.len(), 3);
    let proof = facts.iter().find(|f| f.causal_link.is_some()).unwrap();
    assert_eq!(proof.sources.as_slice(), std::slice::from_ref(&ticket));
    let mut earlier = lookup(40);
    earlier.known_at = proof.time.recorded_at - 1;
    assert!(store
        .recall(&vault, &earlier, 12)
        .await
        .unwrap()
        .facts
        .is_empty());
    let db = rusqlite::Connection::open(dir.path().join("memory.sqlite")).unwrap();
    let count = || {
        db.query_row("SELECT count(*) FROM causal_edges", [], |row| {
            row.get::<_, usize>(0)
        })
        .unwrap()
    };
    assert_eq!(count(), 1);
    store.forget(&vault, "a", &ticket, permit).unwrap();
    assert_eq!(count(), 0);
    assert!(store
        .recall(&vault, &lookup(40), 12)
        .await
        .unwrap()
        .facts
        .is_empty());
}

#[tokio::test]
async fn comparison_revisions_are_durable_bitemporal_and_project_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let vault = VaultId("common".into());
    let store = NativeMemory::open(dir.path()).unwrap();
    let plus = "For Forum, I prefer tea over juice.";
    let minus = "Pour Forum, je préfère juice à tea.";
    let selection = |active: &str, other: &str| {
        json!({
        "claims":[{"quote":1,"kind":"preference","status":"confirmed","group":null,"entities":[]}],
        "comparisons":[{"quote":1,"context":"Forum","preferred":active,"alternative":other}]
    }).to_string()
    };
    let model = Model::spawn(vec![
        selection("tea", "juice"),
        selection("juice", "tea"),
        selection("juice", "tea"),
        selection("tea", "juice"),
    ]);
    let extractor = OpenAiExtractor::new(&model.url, "synthetic")
        .unwrap()
        .with_preference_comparisons();
    let mut sources = vec![];
    for (i, (phrase, project)) in [
        (plus, "kiosk"),
        (minus, "studio"),
        (minus, "kiosk"),
        (plus, "kiosk"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut item = segment(&vault, if i == 3 { 3 } else { i as u8 + 1 });
        if i == 3 {
            item.parent = Some(&sources[2]);
            item.revision_key = [7; 16];
            // Distinct ledger instants without changing the machine clock.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        item.excerpt = Approved::select(phrase, 0..phrase.len(), &[]).unwrap();
        let receipt = store
            .retain_dated(
                "a",
                item,
                Some(project),
                Validity {
                    from: Some(10),
                    until: Some(20),
                },
                permit,
            )
            .unwrap();
        assert_eq!(
            store
                .work_one(&vault, "a", &extractor, permit)
                .await
                .unwrap(),
            Outcome::Indexed(1)
        );
        model.assert_delta("user", phrase);
        sources.push(receipt);
    }
    model.close();
    drop(store);
    let store = NativeMemory::open(dir.path()).unwrap();
    let mut lookup = query(12);
    lookup.project_id = None;
    let hits = store.recall(&vault, &lookup, 10).await.unwrap().facts;
    assert_eq!(hits.len(), 2);
    let kiosk = hits
        .iter()
        .find(|f| f.project_id.as_deref() == Some("kiosk"))
        .unwrap();
    let profile = kiosk.preference.as_ref().unwrap();
    assert_eq!(
        profile.state,
        deep_obsidian_memory::PreferenceState::Repeated
    );
    assert_eq!(profile.evidence.len(), 2);
    assert_eq!(
        hits.iter()
            .find(|f| f.project_id.as_deref() == Some("studio"))
            .unwrap()
            .preference
            .as_ref()
            .unwrap()
            .evidence
            .len(),
        1
    );
    let correction = profile
        .evidence
        .iter()
        .find(|r| r.source == sources[3])
        .unwrap();
    lookup.known_at = correction.time.recorded_at - 1;
    lookup.project_id = Some("kiosk".into());
    let past = store.recall(&vault, &lookup, 10).await.unwrap().facts;
    let previous = past[0].preference.as_ref().unwrap();
    assert_eq!(previous.id, profile.id);
    assert_eq!(
        previous.state,
        deep_obsidian_memory::PreferenceState::Conflicting
    );
    assert!(previous
        .evidence
        .iter()
        .any(|e| e.source == sources[2]
            && e.time.recorded_until == Some(correction.time.recorded_at)));
    assert!(store.forget_own(&vault, "b", &sources[3], permit).is_err());
    assert!(store.forget_own(&vault, "a", &sources[2], permit).is_err());
    for i in [3, 0] {
        store.forget_own(&vault, "a", &sources[i], permit).unwrap();
    }
    assert!(store
        .recall(&vault, &lookup, 10)
        .await
        .unwrap()
        .facts
        .is_empty());
    let db = rusqlite::Connection::open(dir.path().join("memory.sqlite")).unwrap();
    for table in ["preference_episodes", "preference_observations"] {
        let n: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(n, 1, "only the studio comparison survives");
    }
}

#[tokio::test]
async fn citation_requires_an_indexed_same_project_receipt_and_two_valid_intervals() {
    let dir = tempfile::tempdir().unwrap();
    let vault = VaultId("common".into());
    let store = NativeMemory::open(dir.path()).unwrap();
    let mut lookup = query(10);
    lookup.query = "rain".into();
    let project = lookup.project_id.as_deref();
    let observation =
        json!({"quote":1,"kind":"observation","status":"confirmed","group":null,"entities":[]});
    let model = Model::spawn(vec![
        json!({"claims":[observation],"links":[]}).to_string(),
        json!({"claims":[observation],"links":[{"kind":"after","fact":1,"proof":2}]}).to_string(),
    ]);
    let extractor = OpenAiExtractor::new(&model.url, "local")
        .unwrap()
        .with_cited_relations();
    let mut first = segment(&vault, 1);
    let rain = "The rain stopped.";
    first.excerpt = Approved::select(rain, 0..rain.len(), &[]).unwrap();
    let anchor = store
        .retain_dated(
            "a",
            first,
            project,
            Validity {
                from: Some(10),
                until: Some(30),
            },
            permit,
        )
        .unwrap();
    let second = || {
        let text = "The bell rang. This happened after [ref].";
        let mut item = segment(&vault, 2);
        item.excerpt = Approved::select(text, 0..text.len(), &[]).unwrap();
        item
    };
    let cite = |project| {
        store.retain_citing(
            "b",
            second(),
            project,
            Validity {
                from: Some(15),
                until: Some(40),
            },
            Some(&anchor),
            permit,
        )
    };
    assert_eq!(cite(project), Err(Error::Unavailable));
    assert_eq!(
        store
            .work_one(&vault, "a", &extractor, permit)
            .await
            .unwrap(),
        Outcome::Indexed(1)
    );
    model.assert_delta("user", rain);
    assert_eq!(cite(Some("other")), Err(Error::Unavailable));
    assert_eq!(cite(project).unwrap(), cite(project).unwrap());
    assert_eq!(
        store.retain_dated(
            "b",
            second(),
            project,
            Validity {
                from: Some(15),
                until: Some(40)
            },
            permit
        ),
        Err(Error::Conflict)
    );
    drop(store);
    let store = NativeMemory::open(dir.path()).unwrap();
    assert_eq!(
        store
            .work_one(&vault, "b", &extractor, permit)
            .await
            .unwrap(),
        Outcome::Indexed(1)
    );
    model.assert_delta("user", "The bell rang.\n2. This happened after [ref].");
    for time in [14, 15, 29, 30] {
        let mut q = lookup.clone();
        q.valid_at = time;
        q.query = "bell".into();
        let hits = store.recall(&vault, &q, 12).await.unwrap().facts;
        assert_eq!(hits.len(), usize::from(time >= 15));
        assert_eq!(
            hits.iter().any(|f| f.citation.is_some()),
            (15..30).contains(&time)
        );
    }
    let db = rusqlite::Connection::open(dir.path().join("memory.sqlite")).unwrap();
    let count = || {
        db.query_row("SELECT count(*) FROM cited_relations", [], |row| {
            row.get::<_, usize>(0)
        })
        .unwrap()
    };
    assert_eq!(count(), 1);
    store.forget(&vault, "a", &anchor, permit).unwrap();
    assert_eq!(count(), 0);
    model.close();
}

#[test]
fn old_profile_without_the_extension_stays_readable_without_auto_migration() {
    let dir = tempfile::tempdir().unwrap();
    let engine = NativeMemory::open(dir.path()).unwrap();
    assert!(engine.supports_citations().unwrap());
    drop(engine);
    let db = rusqlite::Connection::open(dir.path().join("memory.sqlite")).unwrap();
    db.execute_batch("DROP TABLE cited_relations").unwrap();
    drop(db);
    let engine = NativeMemory::open(dir.path()).unwrap();
    assert!(!engine.supports_citations().unwrap());
    engine
        .retain("a", segment(&VaultId("common".into()), 1), None, permit)
        .unwrap();
}
