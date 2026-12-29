use async_trait::async_trait;
use deep_obsidian_memory::*;
use std::sync::Mutex;

struct Federation {
    grants: Mutex<Vec<VaultId>>,
    calls: Mutex<Vec<VaultId>>,
    revoke: bool,
}

fn vault(id: &str) -> VaultId {
    VaultId(id.into())
}

fn query() -> Query {
    Query {
        query: "launch".into(),
        project_id: None,
        valid_at: 4,
        known_at: 5,
    }
}

impl Federation {
    fn new(ids: &[&str]) -> Self {
        Self {
            grants: Mutex::new(ids.iter().map(|id| vault(id)).collect()),
            calls: Mutex::default(),
            revoke: false,
        }
    }
}

impl Access for Federation {
    fn readable(&self) -> Result<Vec<VaultId>, Denied> {
        Ok(self.grants.lock().unwrap().clone())
    }
}

#[async_trait]
impl FactProvider for Federation {
    async fn recall(&self, id: &VaultId, _: &Query, limit: usize) -> Result<Page, Unavailable> {
        self.calls.lock().unwrap().push(id.clone());
        assert_eq!(limit, 16);
        let mut fact = Fact {
            id: "local".into(),
            vault_id: id.clone(),
            kind: Kind::Decision,
            value: "Launch on Monday".into(),
            status: Status::Confirmed,
            by: "lead".into(),
            sources: vec![Source {
                source_id: "e".into(),
                revision: "1".into(),
            }],
            project_id: Some("atlas".into()),
            conflict_group: None,
            time: Timeline::default(),
        };
        let mut facts = vec![];
        match id.0.as_str() {
            "offline" => return Err(Unavailable),
            "foreign" => fact.vault_id = vault("hidden"),
            "slow" => std::future::pending::<()>().await,
            "empty" => {
                return Ok(Page {
                    facts,
                    partial: false,
                })
            }
            "stale" => fact.time.recorded_until = Some(5),
            "private" => fact.value = "Noise".into(),
            "missing-group" => fact.status = Status::Disputed,
            "filtered" | "conflict" | "cutoff" => {
                if id.0 == "filtered" {
                    fact.time.recorded_until = Some(5);
                }
                fact.status = Status::Disputed;
                fact.conflict_group = Some("schedule".into());
                facts.push(fact.clone());
                fact.time.recorded_until = None;
                fact.id = "alternative".into();
                fact.value = "Launch on Tuesday".into();
            }
            _ => {}
        }
        if self.revoke {
            self.grants.lock().unwrap().clear();
        }
        facts.extend([fact.clone(), fact]);
        Ok(Page {
            facts,
            partial: id.0 == "cutoff",
        })
    }
}

#[tokio::test]
async fn aliases_collapse_before_dispatch_and_scopes_can_only_narrow_access() {
    let f = Federation::new(&["private", "shared", "shared"]);
    let denied = recall(&f, &f, None, &query(), Some(&[vault("hidden")]), 1024).await;
    assert_eq!(denied, Err(RecallError::Denied));
    assert!(f.calls.lock().unwrap().is_empty());
    let both = recall(&f, &f, None, &query(), None, 1024).await.unwrap();
    assert_eq!(both.facts.len(), 2);
    assert_eq!(both.facts[0].fact.vault_id, vault("shared"));
    assert_eq!(both.facts[1].fact.vault_id, vault("private"));
    assert_eq!(f.calls.lock().unwrap().len(), 2);
    let filtered = recall(&f, &f, None, &query(), Some(&[vault("shared")]), 1024)
        .await
        .unwrap();
    assert_eq!(filtered.facts, both.facts[..1]);
    let other = Query {
        project_id: Some("other".into()),
        ..query()
    };
    assert!(recall(&f, &f, None, &other, None, 1024)
        .await
        .unwrap()
        .facts
        .is_empty());
}

#[tokio::test]
async fn coverage_and_diagnostics_are_scoped_even_on_provider_failure() {
    let f = Federation::new(&["shared", "foreign", "offline", "stale"]);
    let result = recall(&f, &f, None, &query(), None, 1024).await.unwrap();
    assert!(result.partial);
    assert_eq!(result.incomplete, [vault("foreign"), vault("offline")]);
    assert_eq!(result.facts.len(), 1);
    assert!(!serde_json::to_string(&result).unwrap().contains("hidden"));
    let failed = recall(&f, &f, None, &query(), Some(&[vault("offline")]), 1024).await;
    assert_eq!(failed, Err(RecallError::Unavailable));
    let empty = Federation::new(&["empty"]);
    assert_eq!(
        recall(&empty, &empty, None, &query(), None, 1024)
            .await
            .unwrap(),
        Recall::default()
    );
}

#[tokio::test]
async fn revoke_during_retrieval_cancels_the_response() {
    let mut f = Federation::new(&["shared"]);
    f.revoke = true;
    assert_eq!(
        recall(&f, &f, None, &query(), None, 1024).await,
        Err(RecallError::Denied)
    );
}

#[tokio::test]
async fn alternatives_are_atomic_under_the_wire_limit() {
    let f = Federation::new(&["conflict"]);
    let full = recall(&f, &f, None, &query(), None, 1024).await.unwrap();
    assert_eq!(full.facts.len(), 2);
    let limited = recall(&f, &f, None, &query(), None, full.wire_bytes() - 1)
        .await
        .unwrap();
    assert!(limited.facts.is_empty() && limited.insufficient_budget);
    assert_eq!(
        recall(&f, &f, None, &query(), None, 1).await,
        Err(RecallError::InsufficientBudget)
    );
}

#[tokio::test]
async fn incomplete_profiles_never_settle_disputes_or_hide_timeouts() {
    let f = Federation::new(&["cutoff", "slow", "shared"]);
    let response = recall(&f, &f, None, &query(), None, 1024).await.unwrap();
    assert!(response.partial);
    assert_eq!(response.incomplete, [vault("cutoff"), vault("slow")]);
    assert_eq!(response.facts.len(), 1);
    assert_eq!(response.facts[0].fact.vault_id, vault("shared"));
}

#[tokio::test]
async fn reject_ungrouped_or_temporally_one_sided_disputes() {
    for profile in ["missing-group", "filtered"] {
        let f = Federation::new(&[profile]);
        assert_eq!(
            recall(&f, &f, None, &query(), None, 1024).await,
            Err(RecallError::Unavailable)
        );
    }
}
