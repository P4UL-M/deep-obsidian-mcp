//! Drive the experimental binary one line at a time. Subsequent requests use
//! the opaque receipts from this process, never fabricated revision IDs.

use std::{
    io::{BufRead, BufReader, Write},
    process::{ChildStdin, ChildStdout, Command, Stdio},
};

use deep_obsidian_memory::{Fact, Source, Status};
use serde_json::{json, Value};

#[path = "support/trial_model.rs"]
mod trial_model;
use trial_model::Model;

const FRIDAY: &str = "Decision: Launch on Friday.";
const MONDAY: &str = "Décision : lancement lundi.";
const SUNDAY: &str = "Decision: Launch on Sunday.";

fn claim(quote: &str, status: &str, entity: &str) -> String {
    json!({"claims":[{
        "quote":quote, "kind":"decision", "status":status, "group":null, "entities":[entity]
    }]})
    .to_string()
}

fn friday() -> String {
    claim("Launch on Friday", "confirmed", "Launch")
}

struct Session {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    model: Model,
}

impl Session {
    fn exchange(&mut self, line: &str) -> Value {
        writeln!(self.input, "{line}").unwrap();
        self.input.flush().unwrap();
        let mut reply = String::new();
        assert_ne!(
            self.output.read_line(&mut reply).unwrap(),
            0,
            "missing response"
        );
        assert!(reply.ends_with('\n'), "unterminated JSON line");
        serde_json::from_str(&reply).expect("one JSON object per line")
    }

    fn line(&mut self, line: &str) -> Value {
        let result = self.exchange(line);
        self.model.assert_idle();
        result
    }

    fn drain(&mut self, speaker: &str, text: &str, ok: bool) {
        let result = self.exchange(r#"{"op":"drain"}"#);
        assert_eq!(result, json!({"ok":ok}));
        self.model.assert_delta(speaker, text);
        self.model.assert_idle();
    }

    fn send(&mut self, command: &Value) -> Value {
        self.line(&command.to_string())
    }

    fn accepted(&mut self, command: &Value) -> Source {
        let reply = self.send(command);
        let source: Source = serde_json::from_value(reply["source"].clone()).unwrap();
        assert!(!source.source_id.is_empty() && !source.revision.is_empty());
        assert_eq!(reply, json!({"ok": true, "source": source}));
        assert_eq!(self.send(command), reply, "retry changed its receipt");
        source
    }

    fn recall(&mut self, query: &str) -> Vec<Fact> {
        let reply = self.send(&json!({"op":"recall","query":query}));
        // Pin both the top-level response and the closed, fact-only wire type.
        assert_eq!(reply, json!({"facts": reply["facts"], "partial": false}));
        serde_json::from_value(reply["facts"].clone()).unwrap()
    }
}

fn trial(responses: Vec<String>, check: impl FnOnce(&mut Session)) {
    let dir = tempfile::tempdir().unwrap();
    let model = Model::spawn(responses);
    let mut child = Command::new(env!("CARGO_BIN_EXE_memory-trial"))
        .arg("--synthetic")
        .current_dir(dir.path())
        .env_clear()
        .env("MEMORY_TRIAL_MODEL_URL", &model.url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut session = Session {
        input: child.stdin.take().unwrap(),
        output: BufReader::new(child.stdout.take().unwrap()),
        model,
    };
    check(&mut session);
    drop(session.input);
    assert!(
        session.output.fill_buf().unwrap().is_empty(),
        "unexpected extra output"
    );
    let result = child.wait_with_output().unwrap();
    session.model.close();
    assert!(result.status.success());
    assert!(result.stderr.is_empty(), "unexpected diagnostic output");
}

fn decision() -> Value {
    json!({"op":"retain","id":"m1","speaker":"user","text":FRIDAY})
}

#[test]
fn correction_replaces_the_decision_and_forget_blocks_both_replays() {
    trial(
        vec![friday(), claim("lancement lundi", "confirmed", "lancement")],
        |cli| {
            let original = cli.accepted(&decision());
            assert!(cli.recall("launch").is_empty());
            cli.drain("user", FRIDAY, true);
            assert_eq!(cli.send(&json!({"op":"drain"})), json!({"ok":true}));
            let initial = cli.recall("launch");
            assert_eq!(initial.len(), 1);
            assert!(initial[0].value.contains("Friday"));
            assert_eq!(initial[0].status, Status::Confirmed);
            assert_eq!(initial[0].by, "user");
            assert_eq!(initial[0].sources, std::slice::from_ref(&original));

            let change = json!({
                "op":"correct", "id":"m1", "text":MONDAY, "parent":original
            });
            let corrected = cli.accepted(&change);
            assert_eq!(corrected.source_id, original.source_id);
            assert_ne!(corrected.revision, original.revision);
            assert!(
                cli.recall("Friday").is_empty(),
                "old revision survived correction"
            );
            assert!(
                cli.recall("lancement").is_empty(),
                "unextracted revision was visible"
            );
            cli.drain("user", MONDAY, true);
            let current = cli.recall("lancement");
            assert_eq!(current.len(), 1);
            assert!(current[0].value.contains("lundi"));
            assert_eq!(current[0].status, Status::Confirmed);
            assert_eq!(current[0].by, "user");
            assert_eq!(current[0].sources, std::slice::from_ref(&corrected));
            assert!(cli.recall("Friday").is_empty());

            let forget = json!({"op":"forget", "source":corrected});
            assert_eq!(cli.send(&forget), json!({"ok":true}));
            assert_eq!(cli.send(&decision()), json!({"ok":false}));
            assert_eq!(cli.send(&change), json!({"ok":false}));
            assert_eq!(cli.send(&json!({"op":"drain"})), json!({"ok":true}));
            assert!(cli.recall("lancement").is_empty());
            assert!(cli.recall("Friday").is_empty());
        },
    );
}

#[test]
fn the_assistants_proposal_never_becomes_a_user_decision() {
    trial(
        vec![claim("Launch on Sunday", "proposed", "Launch"), friday()],
        |cli| {
            let suggestion = cli.accepted(&json!({
                "op":"retain","id":"m2","speaker":"assistant_final","text":SUNDAY
            }));
            cli.drain("assistant_final", SUNDAY, true);
            let lead = cli.accepted(&decision());
            cli.drain("user", FRIDAY, true);
            let hits = cli.recall("launch");
            assert_eq!(hits.len(), 2);
            let proposal = hits.iter().find(|f| f.value.contains("Sunday")).unwrap();
            assert_eq!(proposal.status, Status::Proposed);
            assert_eq!(proposal.by, "assistant_final");
            assert_eq!(proposal.sources, [suggestion]);
            let confirmed = hits.iter().find(|f| f.value.contains("Friday")).unwrap();
            assert_eq!(confirmed.status, Status::Confirmed);
            assert_eq!(confirmed.by, "user");
            assert_eq!(confirmed.sources, [lead]);
        },
    );
    trial(vec![], |fresh| assert!(fresh.recall("launch").is_empty()));
}

#[test]
fn malformed_or_unapproved_lines_neither_echo_inputs_nor_mutate_the_store() {
    trial(vec![friday()], |cli| {
        let refused = json!({"ok":false});
        assert_eq!(
            cli.line(r#"{"op":"retain","text":"SYNTHETIC_MARKER","id":"#),
            refused
        );
        for request in [
            json!({"op":"retain","id":"m1","speaker":"user","text":"Decision: Monday.","vaultId":"SYNTHETIC_MARKER"}),
            json!({"op":"retain","id":"m1","speaker":"system","text":"Decision: SYNTHETIC_MARKER."}),
            json!({"op":"retain","id":"m1","speaker":"assistant","text":"Decision: SYNTHETIC_MARKER."}),
            json!({"op":"drain","endpoint":"SYNTHETIC_MARKER"}),
            json!({"op":"recall","query":"launch","notes":true}),
            json!({"op":"unknown","body":"SYNTHETIC_MARKER"}),
        ] {
            assert_eq!(cli.send(&request), refused);
        }
        assert!(cli.recall("Monday").is_empty());
        let source = cli.accepted(&decision());
        cli.drain("user", FRIDAY, true);
        let before = cli.recall("launch");
        assert_eq!(before.len(), 1);
        assert_eq!(
            cli.send(&json!({
                "op":"correct", "id":"m1","text":"Decision: SYNTHETIC_MARKER.",
                "parent":source, "unexpected":true
            })),
            refused
        );
        let mut forged = json!(source);
        forged["extra"] = json!("SYNTHETIC_MARKER");
        assert_eq!(cli.send(&json!({"op":"forget","source":forged})), refused);
        assert_eq!(cli.recall("launch"), before);
    });
}

#[test]
fn search_metacharacters_cannot_broaden_the_request_or_break_the_next_line() {
    trial(vec![friday()], |cli| {
        cli.accepted(&decision());
        cli.drain("user", FRIDAY, true);
        for query in ["*", "\"", "%_", "' OR 1=1 --", "NEAR( )", "() : [ ] ^"] {
            let answer = cli.send(&json!({"op":"recall","query":query}));
            assert!(
                answer == json!({"ok":false}) || answer == json!({"facts":[],"partial":false}),
                "unexpected hit or diagnostic for punctuation"
            );
        }
        let found = cli.recall("launch");
        assert_eq!(found.len(), 1);
        assert!(found[0].value.contains("Friday"));
    });
}

#[test]
fn malformed_output_is_retryable_and_the_model_cannot_promote_an_assistant() {
    let proposal = json!({"op":"retain","speaker":"assistant_final","text":SUNDAY,"id":"m3"});
    trial(
        vec![
            "{SYNTHETIC_MARKER".into(),
            friday(),
            claim("Launch on Sunday", "confirmed", "Launch"),
        ],
        |cli| {
            let source = cli.accepted(&decision());
            cli.drain("user", FRIDAY, false);
            assert!(cli.recall("launch").is_empty());
            cli.drain("user", FRIDAY, true);
            let prior = cli.recall("launch");
            assert_eq!(prior.len(), 1);
            assert_eq!(prior[0].sources, [source]);
            cli.accepted(&proposal);
            cli.drain("assistant_final", SUNDAY, false);
            assert_eq!(cli.recall("launch"), prior);
            assert!(cli.recall("Sunday").is_empty());
        },
    );
}
