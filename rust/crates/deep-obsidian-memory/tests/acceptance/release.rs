//! A lead corrects a date retroactively. A suggestion never becomes a decision.
//! Timestamps are synthetic UTC instants. The provider intentionally ignores
//! time filters so the replay exercises the selection boundary.
use std::sync::Mutex;

use async_trait::async_trait;
use deep_obsidian_memory::*;
use serde_json::{json, Value};

pub fn shared() -> VaultId {
    VaultId("shared".into())
}

pub fn question(known_at: i64) -> Query {
    Query {
        query: "Release".into(),
        project_id: None,
        valid_at: 20,
        known_at,
    }
}

pub fn previous() -> Value {
    json!({
        "id": "d1", "vaultId": "shared", "kind": "decision",
        "value": "Release on Friday", "status": "confirmed", "by": "lead",
        "time": {"validFrom": 10, "recordedAt": 10, "recordedUntil": 30},
        "sources": [{"sourceId": "t1", "revision": "r1"}]
    })
}

pub fn corrected() -> Value {
    json!({
        "id": "d2", "vaultId": "shared", "kind": "decision",
        "value": "Release on Monday", "status": "confirmed", "by": "lead",
        "time": {"validFrom": 10, "recordedAt": 30},
        "sources": [{"sourceId": "t2", "revision": "r1"}]
    })
}

pub fn suggestion() -> Value {
    json!({
        "id": "p1", "vaultId": "shared", "kind": "decision",
        "value": "Release on Sunday", "status": "proposed", "by": "assistant",
        "time": {"recordedAt": 15},
        "sources": [{"sourceId": "t3", "revision": "r1"}]
    })
}

pub fn reference() -> Value {
    json!({
        "vaultId": "shared", "ref": "nr41", "path": "Release.md",
        "anchor": "Migration", "revision": "n4"
    })
}

#[derive(Default)]
pub struct Replay {
    pub calls: Mutex<Vec<String>>,
}

impl Access for Replay {
    fn readable(&self) -> Result<Vec<VaultId>, Denied> {
        // Two mount aliases for the same physical vault.
        Ok(vec![shared(), shared()])
    }
}

#[async_trait]
impl FactProvider for Replay {
    async fn recall(&self, vault: &VaultId, _: &Query, limit: usize) -> Result<Page, Unavailable> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("facts/{}", vault.0));
        assert_eq!(vault, &shared(), "query escaped the authorized bank");

        let decision: Fact = serde_json::from_value(corrected()).unwrap();
        let mut repeated = decision.clone();
        repeated.sources.extend(decision.sources.clone());
        let facts = vec![
            serde_json::from_value(previous()).unwrap(),
            repeated,
            decision,
            serde_json::from_value(suggestion()).unwrap(),
        ];
        Ok(Page {
            partial: facts.len() > limit,
            facts: facts.into_iter().take(limit).collect(),
        })
    }
}

impl Links for Replay {
    fn pointer(&self, fact: &Fact) -> Option<NoteRef> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("metadata/{}", fact.id));
        (fact.id == "d2").then(|| serde_json::from_value(reference()).unwrap())
    }
}
