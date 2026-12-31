//! Loopback JSONL fixture client. Only reads the caller's synthetic stream.
//! Every invocation gets a private, fresh database and one fixed profile.
use deep_obsidian_memory::{
    ledger::{Approved, Segment, Speaker},
    recall, Access, Denied, Encoder, NativeMemory, OpenAiExtractor, Query, Source, VaultId,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{self, BufRead, Write};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Drain {},
    Retain {
        id: String,
        speaker: Role,
        text: String,
    },
    Correct {
        id: String,
        parent: Source,
        text: String,
    },
    Recall {
        query: String,
    },
    Forget {
        source: Source,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    User,
    AssistantFinal,
}

struct Session(VaultId);

impl Access for Session {
    fn readable(&self) -> Result<Vec<VaultId>, Denied> {
        Ok(vec![self.0.clone()])
    }
}

impl Session {
    fn permit(&self, vault: &VaultId, actor: &str) -> bool {
        *vault == self.0 && actor == "user"
    }
}

fn key(fields: &[&str]) -> [u8; 16] {
    let mut hash = Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_le_bytes());
        hash.update(field.as_bytes());
    }
    hash.finalize()[..16]
        .try_into()
        .expect("fixed digest length")
}

fn retain(
    engine: &NativeMemory,
    session: &Session,
    id: String,
    speaker: Speaker,
    text: String,
    parent: Option<Source>,
) -> Option<Value> {
    if id.trim().is_empty() || id.len() > 128 {
        return None;
    }
    let message_key = key(&[&session.0 .0, &id]);
    let revision_key = key(&[parent.as_ref().map_or("", |s| s.revision.as_str()), &text]);
    let segment = Segment {
        destination: &session.0,
        message_key,
        revision_key,
        parent: parent.as_ref(),
        speaker,
        // The fixture uses a fixed observed instant across delivery retries.
        observed_at: 1,
        excerpt: Approved::select(&text, 0..text.len(), &[]).ok()?,
    };
    let source = engine
        .retain("user", segment, None, |v, a| session.permit(v, a))
        .ok()?;
    Some(json!({"ok":true,"source":source}))
}

async fn process(
    engine: &NativeMemory,
    session: &Session,
    model: &OpenAiExtractor,
    bytes: &[u8],
) -> Option<Value> {
    match serde_json::from_slice::<Request>(bytes).ok()? {
        Request::Drain {} => {
            engine
                .work_one(&session.0, "user", model, |v, a| session.permit(v, a))
                .await
                .ok()?;
            Some(json!({"ok":true}))
        }
        Request::Retain { id, speaker, text } => {
            let speaker = match speaker {
                Role::User => Speaker::User,
                Role::AssistantFinal => Speaker::AssistantFinal,
            };
            retain(engine, session, id, speaker, text, None)
        }
        Request::Correct { id, parent, text } => {
            retain(engine, session, id, Speaker::User, text, Some(parent))
        }
        Request::Forget { source } => {
            engine
                .forget(&session.0, "user", &source, |v, a| session.permit(v, a))
                .ok()?;
            Some(json!({"ok":true}))
        }
        Request::Recall { query } => {
            let request = Query {
                query,
                project_id: None,
                valid_at: i64::MAX,
                known_at: i64::MAX,
            };
            let reply = recall(engine, session, None, &request, None, 2048)
                .await
                .ok()?;
            serde_json::to_value(reply).ok()
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    if std::env::args_os().skip(1).ne(["--synthetic"]) {
        eprintln!("Usage: memory-trial --synthetic < approved-fixture.jsonl");
        return std::process::ExitCode::FAILURE;
    }
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => std::process::ExitCode::FAILURE,
    }
}

async fn run() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let engine = NativeMemory::open(dir.path()).map_err(io::Error::other)?;
    let url = std::env::var("MEMORY_TRIAL_MODEL_URL").map_err(io::Error::other)?;
    let model = OpenAiExtractor::new(
        &url,
        &std::env::var("MEMORY_TRIAL_MODEL_NAME").unwrap_or_else(|_| "local".into()),
    )
    .map_err(io::Error::other)?;
    let engine = match std::env::var("MEMORY_TRIAL_EMBEDDINGS_URL") {
        Ok(url) => {
            let name = std::env::var("MEMORY_TRIAL_EMBEDDINGS_NAME").map_err(io::Error::other)?;
            engine.with_encoder(Encoder::new(&url, &name).map_err(io::Error::other)?)
        }
        Err(std::env::VarError::NotPresent) => engine,
        Err(e) => return Err(io::Error::other(e)),
    };
    let session = Session(VaultId("synthetic".into()));
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    const MAX_LINE: u64 = 64 * 1024;
    use io::Read;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let size = input
            .by_ref()
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut buf)?;
        if size == 0 {
            break;
        }
        let result = if size as u64 > MAX_LINE {
            if buf.last() != Some(&b'\n') {
                input.skip_until(b'\n')?;
            }
            None
        } else {
            process(&engine, &session, &model, &buf).await
        };
        writeln!(out, "{}", result.unwrap_or_else(|| json!({"ok":false})))?;
        out.flush()?;
    }
    Ok(())
}
