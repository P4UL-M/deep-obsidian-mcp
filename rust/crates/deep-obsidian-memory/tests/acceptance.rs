//! Offline, labelled contract replay. The paired follow-up through the existing
//! note tools lives in the server suite. No extractor, provider or real vault.
#[path = "acceptance/release.rs"]
mod release;

use std::collections::HashSet;

use deep_obsidian_memory::*;
use release::*;
use serde_json::{json, Value};

async fn run(known_at: i64, pointers: bool, budget: usize) -> (Value, Vec<String>) {
    let replay = Replay::default();
    let links = pointers.then_some(&replay as &dyn Links);
    let result = recall(&replay, &replay, links, &question(known_at), None, budget)
        .await
        .unwrap();
    let wire = serde_json::to_vec(&result).unwrap();
    assert!(wire.len() <= budget);
    (
        serde_json::from_slice(&wire).unwrap(),
        replay.calls.into_inner().unwrap(),
    )
}

// Compare the entire public payload against the labels. The server may rank
// the decision and suggestion either way, but the paired arms must agree.
fn check_release(wire: &Value, calls: &[String], linked: bool) -> Result<(), &'static str> {
    let mut expected = corrected();
    let mut expected_calls = vec!["facts/shared".to_string()];
    if linked {
        expected["noteRefs"] = json!([reference()]);
        expected_calls.extend(["metadata/d2".into(), "metadata/p1".into()]);
    }
    if calls.first() != expected_calls.first()
        || calls.len() != expected_calls.len()
        || expected_calls.iter().any(|call| !calls.contains(call))
    {
        return Err("unapproved call");
    }
    let facts = wire["facts"].as_array().ok_or("missing facts")?;
    for fact in facts {
        let mut origins = HashSet::new();
        for source in fact["sources"].as_array().ok_or("missing sources")? {
            if !origins.insert((&fact["vaultId"], &source["sourceId"], &source["revision"])) {
                return Err("duplicate origin");
            }
        }
    }
    if !facts.contains(&expected) {
        return Err("missing or altered correction");
    }
    if wire != &json!({"facts": [expected, suggestion()], "partial": false})
        && wire != &json!({"facts": [suggestion(), expected], "partial": false})
    {
        return Err("unexpected evidence or payload");
    }
    Ok(())
}

#[tokio::test]
async fn paired_replay_preserves_order_status_and_origins_at_equal_budgets() {
    for budget in [1024, 2048] {
        let (plain, plain_calls) = run(30, false, budget).await;
        check_release(&plain, &plain_calls, false).unwrap();
        let (mut linked, linked_calls) = run(30, true, budget).await;
        check_release(&linked, &linked_calls, true).unwrap();
        for hit in linked["facts"].as_array_mut().unwrap() {
            hit.as_object_mut().unwrap().remove("noteRefs");
        }
        assert_eq!(plain, linked);
    }
}

#[tokio::test]
async fn smaller_budget_drops_the_reference_before_any_fact() {
    let (plain, _) = run(30, false, 1024).await;
    let exact = serde_json::to_vec(&plain).unwrap().len();
    let (linked, _) = run(30, true, exact).await;
    assert_eq!(plain, linked);
}

#[tokio::test]
async fn correction_changes_the_recorded_view_at_the_boundary() {
    let (old, _) = run(29, false, 1024).await;
    let facts = old["facts"].as_array().unwrap();
    assert_eq!(facts.len(), 2);
    assert!(facts.contains(&previous()));
    assert!(facts.contains(&suggestion()));
    let (current, calls) = run(30, false, 1024).await;
    check_release(&current, &calls, false).unwrap();
}

#[tokio::test]
async fn release_oracle_rejects_mutated_results_and_traces() {
    let (wire, mut calls) = run(30, true, 1024).await;
    check_release(&wire, &calls, true).unwrap();
    let decision = wire["facts"]
        .as_array()
        .unwrap()
        .iter()
        .position(|v| v["id"] == "d2")
        .unwrap();

    let mut dropped = wire.clone();
    dropped["facts"].as_array_mut().unwrap().remove(decision);
    assert!(check_release(&dropped, &calls, true).is_err());

    let mut leaked = wire.clone();
    leaked["facts"][decision]["noteRefs"][0]["vaultId"] = json!("private");
    assert!(check_release(&leaked, &calls, true).is_err());

    let mut doubled = wire.clone();
    let origins = doubled["facts"][decision]["sources"]
        .as_array_mut()
        .unwrap();
    origins.push(origins[0].clone());
    assert_eq!(
        check_release(&doubled, &calls, true),
        Err("duplicate origin")
    );

    let mut mixed = wire.clone();
    mixed["facts"][decision]["excerpt"] = json!("run migrate --check");
    assert!(check_release(&mixed, &calls, true).is_err());

    calls.push("hybrid_search".into());
    assert_eq!(check_release(&wire, &calls, true), Err("unapproved call"));
}

#[tokio::test]
async fn cross_vault_reference_is_suppressed_even_from_a_faulty_resolver() {
    struct WrongTarget;
    impl Links for WrongTarget {
        fn pointer(&self, _: &Fact) -> Option<NoteRef> {
            let mut pointer: NoteRef = serde_json::from_value(reference()).unwrap();
            pointer.vault_id = VaultId("private".into());
            Some(pointer)
        }
    }

    let (plain, _) = run(30, false, 1024).await;
    let replay = Replay::default();
    let linked = recall(
        &replay,
        &replay,
        Some(&WrongTarget),
        &question(30),
        None,
        1024,
    )
    .await
    .unwrap();
    assert_eq!(serde_json::to_value(linked).unwrap(), plain);
}
