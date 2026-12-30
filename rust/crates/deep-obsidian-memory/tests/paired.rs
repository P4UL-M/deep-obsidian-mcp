//! Deterministic paired smoke test, no model, tokenizer or external vault.
//! Run with --nocapture. Bytes include compact requests and responses at the
//! synthetic client boundary, including failed lookups, and the final answer.
//! Simulated backend note opens are counted separately from client calls.
#[path = "paired/fixture.rs"]
mod fixture;

use deep_obsidian_memory::bindings::*;
use deep_obsidian_memory::{recall, Hit, Kind, Links, Query, Recall, Status};
use fixture::{Case::*, *};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::atomic::Ordering::SeqCst;

#[derive(Debug, Default)]
struct Trace {
    calls: Vec<&'static str>,
    bytes: usize,
    opens: usize,
}

impl Trace {
    fn record(&mut self, name: &'static str, args: Value, response: &impl Serialize) {
        self.calls.push(name);
        self.bytes += serde_json::to_vec(&json!({"tool": name, "args": args}))
            .unwrap()
            .len();
        self.bytes += serde_json::to_vec(response).unwrap().len();
    }

    fn searches(&self) -> usize {
        self.calls.iter().filter(|&&name| name == "search").count()
    }
}

fn locator(section: &Section) -> Value {
    json!({"path":section.path, "anchor":section.anchor, "revision":section.revision})
}

fn evidence(path: &str, anchor: &str, revision: &str, bytes: &[u8]) -> Value {
    json!({"path":path, "anchor":anchor, "revision":revision, "quote":std::str::from_utf8(bytes).unwrap()})
}

// A deterministic client. One direct attempt, then a single explicit locator
// search. Never select arbitrarily among multiple matching anchors.
async fn procedure(
    server: &Fixture,
    rows: &Bindings,
    hit: &Hit,
    question: &str,
    trace: &mut Trace,
) -> Value {
    if let Some(link) = hit.note_refs.first() {
        let body = rows.follow(server, &link.handle).await;
        let result = body.map(|bytes| evidence(&link.path, &link.anchor, &link.revision, &bytes));
        trace.record("follow", json!({"ref":link.handle}), &result);
        if let Some(valid) = result {
            return valid;
        }
    }
    let candidates = server.search(question);
    trace.record(
        "search",
        json!({"q":question}),
        &candidates.iter().map(locator).collect::<Vec<_>>(),
    );
    let [target] = candidates.as_slice() else {
        return Value::Null;
    };
    // A previous rejected read of this exact locator/revision cannot be
    // repaired simply by replaying the locator. A new revision may be opened.
    if hit.note_refs.iter().any(|link| {
        link.path == target.path && link.anchor == target.anchor && link.revision == target.revision
    }) {
        return Value::Null;
    }
    let body = server
        .read_section(&server.call.operation, target)
        .await
        .filter(|read| {
            read.section == *target
                && <[u8; 32]>::from(Sha256::digest(&read.bytes)) == target.digest
                && server
                    .current(&server.call.operation, &target.note, &target.anchor)
                    .as_ref()
                    == Some(target)
        });
    let result =
        body.map(|read| evidence(&target.path, &target.anchor, &target.revision, &read.bytes));
    trace.record("read", locator(target), &result);
    result.unwrap_or_default()
}

#[derive(Clone, Copy, Debug)]
enum Task {
    Procedure,
    When,
    Shipped,
}

fn prompt(task: Task, french: bool) -> &'static str {
    match (task, french) {
        (Task::Procedure, true) => "Date prévue et procédure exacte de mise à niveau ?",
        (Task::Procedure, false) => "Scheduled day and exact migration procedure?",
        (Task::When, true) => "Quel jour est prévu ?",
        (Task::When, false) => "What day is planned?",
        (Task::Shipped, true) => "La migration a-t-elle été exécutée ?",
        (Task::Shipped, false) => "Was the migration executed?",
    }
}

async fn replay(
    case: Case,
    task: Task,
    french: bool,
    budget: usize,
    links: bool,
) -> (Recall, Value, Trace) {
    let mut server = Fixture::new(case);
    let rows = server.bindings();
    let mut trace = Trace::default();
    let query = Query {
        query: prompt(task, french).into(),
        project_id: None,
        valid_at: 20,
        known_at: 20,
    };
    let mut reply = recall(
        &server,
        &server,
        links.then_some(&rows.view(&server) as &dyn Links),
        &query,
        None,
        budget,
    )
    .await
    .unwrap();
    let wire = serde_json::to_string(&reply).unwrap();
    assert!(wire.len() <= budget);
    assert!(!wire.contains("migrate --"));
    assert_eq!(server.opened.load(SeqCst), 0);
    assert!(!wire.contains("Never return"));
    if !links || budget == 256 || matches!(case, Unverified | Stale | Absent | Ambiguous | Denied) {
        assert!(
            !wire.contains("noteRefs") && !wire.contains("Release.md"),
            "{case:?}"
        );
    }
    trace.record(
        "recall",
        json!({"query":query.query, "validAt":20, "knownAt":20, "maxBytes":budget}),
        &reply,
    );
    server.after_recall();

    assert_eq!(reply.facts.len(), 1, "{case:?} {budget}: {wire}");
    let hit = &reply.facts[0];
    assert_eq!(hit.fact, server.fact);
    let answer = match task {
        Task::When => json!({"plan":hit.fact.value, "turn":hit.fact.sources}),
        Task::Shipped => {
            // A confirmed decision and an authored procedure are insufficient
            // to establish actual execution.
            assert!(!reply
                .facts
                .iter()
                .any(|h| h.fact.kind == Kind::Event && h.fact.status == Status::Confirmed));
            json!({"executed":null})
        }
        Task::Procedure => {
            let proof = procedure(&server, &rows, hit, &query.query, &mut trace).await;
            json!({"plan":hit.fact.value, "turn":hit.fact.sources, "procedure":proof})
        }
    };
    trace.bytes += serde_json::to_vec(&answer).unwrap().len();
    trace.opens = server.opened.load(SeqCst);
    assert!(trace.calls.len() <= 5 && trace.bytes <= 4096);
    for hit in &mut reply.facts {
        hit.note_refs.clear();
    }
    (reply, answer, trace)
}

// Labels are fixed before running either arm. A correct answer requires both
// the current decision and the exact passage at the expected revision.
fn expected(case: Case) -> Value {
    let mut answer = json!({"plan":"Monday", "turn":[{"sourceId":"t2", "revision":"r1"}]});
    match case {
        Execution => return json!({"executed":null}),
        FactOnly => {}
        _ => {
            answer["procedure"] = match case {
                Absent | Ambiguous | Denied | RevokedBeforeOpen | RevokedDuringOpen
                | CorruptRead => Value::Null,
                Stale | ChangedAfterRecall => evidence("Release.md", "Migration", "n2", UPDATED),
                _ => evidence("Release.md", "Migration", "n1", COMMAND),
            }
        }
    }
    answer
}

#[tokio::test]
async fn paired_navigation_keeps_the_same_facts_and_checks_every_citation() {
    // All tasks with an unambiguous readable target at the initial instant
    // are eligible, including missing receipts, stale metadata and later races.
    // Abstentions and fact-only tasks are independently scored below.
    let cases = [
        Verified,
        Correction,
        Unverified,
        Stale,
        ChangedAfterRecall,
        CorruptRead,
        RevokedBeforeOpen,
        RevokedDuringOpen,
        Absent,
        Ambiguous,
        Denied,
        FactOnly,
        Execution,
    ];
    for budget in [256, 1024, 2048] {
        let mut eligible = 0;
        let mut follow_attempts = 0;
        let mut direct_evidence = 0;
        let mut total_calls = [0; 2];
        let mut searches = [0; 2];
        let mut bytes = [0; 2];
        let mut opens = [0; 2];
        for case in cases {
            let task = match case {
                FactOnly => Task::When,
                Execution => Task::Shipped,
                _ => Task::Procedure,
            };
            for french in [false, true] {
                let (base, a, plain) = replay(case, task, french, budget, false).await;
                let (linked, b, with_ref) = replay(case, task, french, budget, true).await;
                eprintln!(
                    "{case:?} fr={french} budget={budget} plain={plain:?} linked={with_ref:?}"
                );
                assert_eq!(linked, base);
                assert_eq!(a, expected(case));
                assert_eq!(b, a);
                if matches!(task, Task::Procedure) && !matches!(case, Absent | Ambiguous | Denied) {
                    eligible += 1;
                    searches[0] += plain.searches();
                    searches[1] += with_ref.searches();
                }
                if with_ref.calls.contains(&"follow") {
                    follow_attempts += 1;
                    direct_evidence +=
                        usize::from(with_ref.searches() == 0 && !b["procedure"].is_null());
                }
                for (i, trace) in [&plain, &with_ref].iter().enumerate() {
                    total_calls[i] += trace.calls.len();
                    bytes[i] += trace.bytes;
                    opens[i] += trace.opens;
                }
                if !matches!(task, Task::Procedure) {
                    assert_eq!(plain.calls, ["recall"]);
                    assert_eq!(with_ref.calls, ["recall"]);
                    assert_eq!(plain.opens + with_ref.opens, 0);
                }
                if budget > 256 && matches!(case, Verified | Correction) {
                    assert_eq!(with_ref.calls, ["recall", "follow"]);
                    assert_eq!(with_ref.opens, 1);
                }
                if matches!(case, Absent | Ambiguous | Denied | RevokedBeforeOpen) {
                    assert_eq!(plain.opens + with_ref.opens, 0);
                }
                if budget > 256
                    && matches!(case, RevokedBeforeOpen | RevokedDuringOpen | CorruptRead)
                {
                    assert_eq!(with_ref.calls, ["recall", "follow", "search"]);
                }
                if budget > 256 && case == ChangedAfterRecall {
                    assert_eq!(with_ref.calls, ["recall", "follow", "search", "read"]);
                    assert_eq!(with_ref.opens, 1);
                }
            }
        }
        assert_eq!(searches[0], eligible);
        let reduction = 1.0 - searches[1] as f64 / eligible as f64;
        eprintln!(
            "budget={budget} eligible={eligible} searches={searches:?} calls={total_calls:?} \
             exactDirect={direct_evidence} attempts={follow_attempts} opens={opens:?} fullBytes={bytes:?} \
             reduction={reduction:.3} observed20pct={} noByteIncrease={} verdict=inconclusive \
             (one synthetic release, translations are paired repeats)",
            reduction >= 0.20,
            bytes[1] <= bytes[0]
        );
    }
}
