//! Explicit sandbox attachment for authenticated synthetic multiuser hosts.
//! The installed service never calls this constructor.
mod access;

use crate::{mcp::AppState, protocol::ToolDefinition};
use access::Profiles;
use anyhow::{ensure, Context};
use deep_obsidian_memory::{
    ledger::{Approved, Segment, Speaker, Validity},
    recall, Access, Encoder, NativeMemory, OpenAiExtractor, Query, Source, Worker,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const REFUSED: &str = "memory request unavailable";
const CAPTURE: &str = "capture";
const RECALL: &str = "recall";
const FORGET: &str = "forget_contribution";
const PROGRESS: &str = "memory_status";

pub(crate) struct Sandbox {
    engine: NativeMemory,
    profiles: Arc<Profiles>,
    citations: bool,
    _worker: Worker,
}

impl AppState {
    /// Explicit opt-in before accepting any sessions. Use a dedicated test
    /// control store, a private directory and stable operator-issued IDs.
    /// Dropping the last service state stops the worker. Restart with the same
    /// directory and control store to resume authorized pending work.
    #[doc(hidden)]
    pub fn with_memory_sandbox(
        mut self,
        path: &Path,
        bindings: &[(&str, &str)],
        extractor: OpenAiExtractor,
        encoder: Option<Encoder>,
    ) -> anyhow::Result<Self> {
        ensure!(
            self.native_memory.is_none() && self.access.is_none() && self.multiuser_enabled(),
            "requires an unscoped multiuser sandbox"
        );
        tokio::runtime::Handle::try_current().context("memory requires a Tokio runtime")?;
        let directory = path.canonicalize()?;
        for mount in self.config.mount_table() {
            if let deep_obsidian_types::MountBackendConfig::Filesystem { vault_path, .. } =
                &mount.backend
            {
                ensure!(
                    !directory.starts_with(vault_path.canonicalize()?),
                    "memory must live outside vaults"
                );
            }
        }
        let profiles = Arc::new(Profiles::bind(&self, bindings)?);
        let mut engine = NativeMemory::open_bound(&directory, profiles.fingerprint()?)?;
        if let Some(e) = encoder {
            engine = engine.with_encoder(e);
        }
        let live = profiles.clone();
        let generation = profiles.clone();
        let citations = extractor.accepts_citations();
        ensure!(
            !citations || engine.supports_citations()?,
            "citations require a fresh sandbox"
        );
        let worker = engine.start_fenced_worker(
            extractor,
            move |vault, actor| live.write(vault, actor),
            move || generation.revision().ok(),
        );
        self.native_memory = Some(Arc::new(Sandbox {
            engine,
            profiles,
            citations,
            _worker: worker,
        }));
        Ok(self)
    }
}

pub(crate) fn handles(name: &str) -> bool {
    matches!(name, CAPTURE | RECALL | PROGRESS | FORGET)
}

impl Sandbox {
    pub(crate) fn definitions(&self) -> [ToolDefinition; 4] {
        let string = json!({"type":"string","minLength":1,"maxLength":256});
        let destination =
            json!({"type":"string","minLength":1,"description":"One explicit writable mount ID."});
        let seconds = json!({"type":"integer","description":"Explicit UTC Unix seconds."});
        let receipt = json!({"type":"object","additionalProperties":false,"required":["sourceId","revision"],"properties":{"sourceId":string,"revision":string}});
        let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
            ToolDefinition {
                name: name.into(),
                description: description.into(),
                annotations: Some(
                    json!({"readOnlyHint":matches!(name, RECALL|PROGRESS),"destructiveHint":name == FORGET}),
                ),
                execution: None,
                input_schema: json!({"type":"object","additionalProperties":false,"properties":properties,"required":required}),
            }
        };
        let mut capture = json!({"destination":destination,"messageId":string,"text":{"type":"string","minLength":1,"maxLength":8192},
        "parent":receipt,"validFrom":seconds,"validUntil":seconds});
        let mut description = String::from("Queue one explicitly approved first-person contribution for background indexing. Only send the approved user delta. Reuse messageId for retries. Supply the previous receipt as parent for a correction. Only supply explicitly stated validity bounds, inclusive start and exclusive end.");
        if self.citations {
            capture["reference"] = receipt.clone();
            description.push_str(" For an explicit citation supply reference with the current indexed one-fact receipt from this mount. Send one assertion and its approved witness sentence, e.g. This happened after [ref]. Reference is independent of parent.");
        }
        [
        tool(CAPTURE,&description,capture,
            &["destination","messageId","text"]),
        tool(RECALL,"Search indexed facts with provenance across currently readable vaults. validAt selects the effective time and knownAt the retrieval history cutoff. Both default to now. To read notes use load_knowledge explicitly.",
            json!({"query":{"type":"string","minLength":1,"maxLength":1024},"validAt":seconds,"knownAt":seconds}),&["query"]),
        tool(PROGRESS,"Inspect your own pending and completed work on one writable mount.",
            json!({"destination":destination}),&["destination"]),
        tool(FORGET,"Erase your own entire contribution history from one writable vault using its current receipt.",
            json!({"destination":destination,"source":receipt}),&["destination","source"])
    ]
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Capture {
    destination: String,
    message_id: String,
    text: String,
    parent: Option<Source>,
    reference: Option<Source>,
    valid_from: Option<i64>,
    valid_until: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Forget {
    destination: String,
    source: Source,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Search {
    query: String,
    known_at: Option<i64>,
    valid_at: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    destination: String,
}

fn opaque_key(fields: &[&str]) -> [u8; 16] {
    let mut hash = Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_le_bytes());
        hash.update(field.as_bytes());
    }
    hash.finalize()[..16]
        .try_into()
        .expect("fixed digest length")
}

impl Sandbox {
    pub(crate) async fn call(
        &self,
        state: &AppState,
        name: &str,
        args: &Value,
    ) -> Result<Value, String> {
        self.dispatch(state, name, args)
            .await
            .map_err(|_| REFUSED.to_owned())
    }

    async fn dispatch(&self, state: &AppState, name: &str, args: &Value) -> anyhow::Result<Value> {
        let actor = &state.access.as_ref().context(REFUSED)?.principal.user_id;
        let profiles = &self.profiles;
        let audience = profiles.read(state)?;
        let revision = profiles.revision()?;
        let permit = |vault: &_, id: &str| {
            id == actor && profiles.revision().ok() == Some(revision) && profiles.write(vault, id)
        };
        let result = match name {
            CAPTURE => {
                let capture: Capture = serde_json::from_value(args.clone())?;
                ensure!(
                    !capture.message_id.trim().is_empty()
                        && capture.message_id.len() <= 256
                        && !capture.message_id.contains(char::is_control),
                    REFUSED
                );
                let vault = profiles.destination(state, &capture.destination)?;
                let text = capture.text.as_str();
                let segment = Segment {
                    destination: &vault,
                    message_key: opaque_key(&[actor, &capture.message_id]),
                    revision_key: opaque_key(&[
                        capture.parent.as_ref().map_or("", |r| &r.revision),
                        text,
                    ]),
                    parent: capture.parent.as_ref(),
                    speaker: Speaker::User,
                    // Client clocks and event dates are untrusted. Zero denotes
                    // unknown observation time across transport retries.
                    observed_at: 0,
                    excerpt: Approved::select(text, 0..text.len(), &[])?,
                };
                let valid = Validity {
                    from: capture.valid_from,
                    until: capture.valid_until,
                };
                ensure!(capture.reference.is_none() || self.citations, REFUSED);
                let source = self.engine.retain_citing(
                    actor,
                    segment,
                    None,
                    valid,
                    capture.reference.as_ref(),
                    permit,
                )?;
                json!({"source":source})
            }
            FORGET => {
                let input: Forget = serde_json::from_value(args.clone())?;
                let vault = profiles.destination(state, &input.destination)?;
                self.engine
                    .forget_own(&vault, actor, &input.source, permit)?;
                json!({"forgotten":true})
            }
            PROGRESS => {
                let input: Progress = serde_json::from_value(args.clone())?;
                let vault = profiles.destination(state, &input.destination)?;
                let status = self.engine.progress(&vault, actor, permit)?;
                json!({"queued":status.queued,"leased":status.leased,"exhausted":status.exhausted,"committed":status.committed})
            }
            RECALL => {
                let input: Search = serde_json::from_value(args.clone())?;
                ensure!(input.query.len() <= 1024, REFUSED);
                let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
                let query = Query {
                    query: input.query,
                    project_id: None,
                    known_at: input.known_at.unwrap_or(now).min(now),
                    valid_at: input.valid_at.unwrap_or(now),
                };
                let response = recall(&self.engine, &audience, None, &query, None, 2048).await?;
                serde_json::to_value(response)?
            }
            _ => anyhow::bail!(REFUSED),
        };
        let event_mount = args.get("destination").and_then(Value::as_str);
        state
            .control
            .as_ref()
            .context(REFUSED)?
            .record_event(actor, event_mount, name)?;
        audience.readable()?;
        ensure!(profiles.revision()? == revision, REFUSED);
        Ok(result)
    }
}
