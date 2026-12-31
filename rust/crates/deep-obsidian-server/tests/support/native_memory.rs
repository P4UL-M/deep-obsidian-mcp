//! Exercise the native ledger and provider under the fixture's live grants.
#[path = "../../../deep-obsidian-memory/tests/support/trial_model.rs"]
mod trial_model;

use super::{Audience, Fixture, Profiles, Role, BINDINGS};
use deep_obsidian_memory::{
    ledger::{Approved, Error, Segment, Speaker},
    recall, Access, NativeMemory, OpenAiExtractor, Query, Source, VaultId,
};
use serde_json::json;
use trial_model::Model;

fn principal<'a>(access: &'a Audience<'_>) -> &'a str {
    &access.session.access.as_ref().unwrap().principal.user_id
}

fn permit<'a>(access: &'a Audience<'a>) -> impl Fn(&VaultId, &str) -> bool + 'a {
    move |vault, actor| actor == principal(access) && access.destination(vault).is_ok()
}

fn capture(
    memory: &NativeMemory,
    access: &Audience<'_>,
    vault: &VaultId,
    key: u8,
    text: &str,
) -> Result<Source, Error> {
    let segment = Segment {
        destination: vault,
        message_key: [key; 16],
        revision_key: [key; 16],
        parent: None,
        speaker: Speaker::User,
        observed_at: 1,
        excerpt: Approved::select(text, 0..text.len(), &[])?,
    };
    memory.retain(principal(access), segment, None, permit(access))
}

async fn visible(memory: &NativeMemory, access: &Audience<'_>, expected: &[(&str, &str)]) {
    let query = Query {
        query: "Launch".into(),
        project_id: None,
        known_at: i64::MAX,
        valid_at: i64::MAX,
    };
    let page = recall(memory, &access.request().unwrap(), None, &query, None, 4096)
        .await
        .unwrap();
    let mut actual: Vec<_> = page
        .facts
        .iter()
        .map(|h| (h.fact.vault_id.0.as_str(), h.fact.value.as_str()))
        .collect();
    actual.sort_unstable();
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn native_contributions_follow_live_grants_and_the_delegated_audience() {
    exercise(None).await;
}

#[tokio::test]
#[ignore = "requires a dedicated synthetic loopback extraction model"]
async fn live_model_under_server_grants() {
    let url = std::env::var("MEMORY_TRIAL_MODEL_URL").unwrap();
    let name = std::env::var("MEMORY_TRIAL_MODEL_NAME").unwrap();
    exercise(Some(OpenAiExtractor::new(&url, &name).unwrap())).await;
}

async fn exercise(live: Option<OpenAiExtractor>) {
    let fixture = Fixture::new(Role::Reader).await;
    let profiles = Profiles::bind(&fixture.state, BINDINGS).unwrap();
    let paul = fixture.as_paul();
    let laura = fixture.as_laura();
    let author = Audience {
        profiles: &profiles,
        session: &paul,
        recipient: None,
    };
    let member = Audience {
        session: &laura,
        ..author
    };
    let task = Audience {
        recipient: Some(&laura),
        ..author
    };
    let a = VaultId("v1".into());
    let b = VaultId("v2".into());
    let shared = VaultId("v3".into());

    let state = tempfile::tempdir().unwrap();
    let memory = NativeMemory::open(state.path()).unwrap();
    let approved = [
        (&author, &a, "Launch on Friday"),
        (&member, &b, "Launch on Sunday"),
        (&author, &shared, "Launch on Monday"),
    ];
    let responses = approved
        .iter()
        .map(|(_, _, quote)| {
            json!({"claims":[{
                "quote": quote,
                "kind": "decision",
                "status": "confirmed",
                "group": null,
                "entities": ["Launch"]
            }]})
            .to_string()
        })
        .collect();
    let fixture_model = live.is_none().then(|| Model::spawn(responses));
    let extractor = live.unwrap_or_else(|| {
        OpenAiExtractor::new(&fixture_model.as_ref().unwrap().url, "fixture").unwrap()
    });

    // A reader cannot publish. A delegated task cannot publish to its author's
    // private vault. Reusing an opaque key in another vault is intentional.
    for (actor, vault) in [(&member, &shared), (&task, &a), (&author, &b)] {
        assert_eq!(
            capture(&memory, actor, vault, 1, "Launch on Saturday"),
            Err(Error::Unavailable)
        );
    }
    for (actor, vault, quote) in approved {
        capture(&memory, actor, vault, 1, quote).unwrap();
        if let Some(model) = &fixture_model {
            model.assert_idle();
        }
        memory
            .work_one(vault, principal(actor), &extractor, permit(actor))
            .await
            .unwrap();
        if let Some(model) = &fixture_model {
            model.assert_delta("user", quote);
        }
    }
    let private_a = ("v1", "Launch on Friday");
    let private_b = ("v2", "Launch on Sunday");
    let common = ("v3", "Launch on Monday");
    visible(&memory, &author, &[private_a, common]).await;
    visible(&memory, &member, &[private_b, common]).await;
    visible(&memory, &task, &[common]).await;

    // Authorization must be live at dispatch, even for an already queued job.
    let control = fixture.state.control.as_ref().unwrap();
    control
        .grant("laura", "shared", Role::Editor, &["shared".into()])
        .unwrap();
    capture(&memory, &member, &shared, 2, "Launch on Tuesday").unwrap();
    let in_flight = task.request().unwrap();
    control.revoke("laura", "shared").unwrap();
    assert!(in_flight.readable().is_err());
    assert!(matches!(
        memory
            .work_one(&shared, principal(&member), &extractor, permit(&member))
            .await,
        Err(Error::Unavailable)
    ));
    visible(&memory, &member, &[private_b]).await;
    visible(&memory, &task, &[]).await;
    visible(&memory, &author, &[private_a, common]).await;
    if let Some(model) = fixture_model {
        model.close();
    }
}
