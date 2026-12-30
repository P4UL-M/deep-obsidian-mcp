//! Offline replay of https://developers.openai.com/codex/hooks
//! Only generated fixtures enter this client. No real hook registration.
use deep_obsidian_memory::{
    ledger::{Approved, Error, Ledger, Segment, Speaker},
    Source, VaultId,
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use std::io::{Read, Write};

#[derive(Deserialize)]
struct Hook {
    session_id: String,
    turn_id: String,
    #[serde(flatten)]
    event: Event,
}

#[derive(Deserialize)]
#[serde(tag = "hook_event_name")]
enum Event {
    UserPromptSubmit {
        prompt: String,
    },
    Stop {
        stop_hook_active: bool,
        last_assistant_message: Option<String>,
    },
    Interrupt,
}

// Only a trusted local opt-in can select the audience. Never use a destination,
// speaker, clock, policy or actor supplied in the hook's untrusted JSON.
pub struct Binding {
    pub actor: &'static str,
    pub vault: VaultId,
    pub session: &'static str,
    pub turn: &'static str,
    pub approved_prompt: &'static str,
    pub approved_answer: Option<&'static str>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Outcome {
    Disabled,
    Pending,
    Sealed,
    Replay,
    Gap,
    Interrupted,
}

/// One bounded turn in a private local spool. The fixture injects a stable
/// opaque key for this particular installation, session, branch and turn.
pub struct Spool(pub Connection);

impl Spool {
    pub fn new(db: Connection) -> Result<Self, Error> {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS turns(
                 vault TEXT NOT NULL, actor TEXT NOT NULL, turn_key BLOB NOT NULL,
                 submitted INTEGER NOT NULL, stopped INTEGER,
                 prompt TEXT, answer TEXT, user_key BLOB NOT NULL, answer_key BLOB NOT NULL,
                 PRIMARY KEY (vault, actor, turn_key)
             ) STRICT;",
        )?;
        Ok(Self(db))
    }

    /// The caller records failures out of band. Never echo a body or inject
    /// context into stdout. A lost acknowledgement permits an exact replay.
    pub fn hook(
        &mut self,
        binding: Option<&Binding>,
        key: [u8; 16],
        now: i64,
        input: impl Read,
        mut output: impl Write,
    ) -> Result<Outcome, Error> {
        let result = match binding {
            Some(b) => self.stage(b, key, now, input),
            None => Ok(Outcome::Disabled),
        };
        output.write_all(b"{}\n").map_err(|_| Error::Storage)?;
        result
    }

    fn stage(
        &mut self,
        b: &Binding,
        key: [u8; 16],
        now: i64,
        input: impl Read,
    ) -> Result<Outcome, Error> {
        let mut bytes = Vec::new();
        input
            .take(65537)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Invalid)?;
        if bytes.len() > 65536 {
            return Err(Error::Invalid);
        }
        let hook: Hook = serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?;
        if hook.session_id != b.session || hook.turn_id != b.turn {
            return Err(Error::Unavailable);
        }
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior = tx
            .query_row(
                "SELECT prompt, stopped FROM turns WHERE vault=? AND actor=? AND turn_key=?",
                params![b.vault.0, b.actor, key],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)),
            )
            .optional()?;
        if matches!(prior, Some((_, Some(_)))) {
            return Ok(Outcome::Replay);
        }
        let outcome = match hook.event {
            Event::UserPromptSubmit { prompt } => {
                // A fixture uses exact, separately approved lines. Adjacent
                // content, paths, prompts from other sessions and tool results
                // cannot migrate into the shared evidence.
                let selected = select(&prompt, b.approved_prompt)?;
                if let Some((staged, _)) = prior {
                    if staged.as_deref() != Some(selected) {
                        return Err(Error::Conflict);
                    }
                    return Ok(Outcome::Replay);
                }
                tx.execute(
                    "INSERT INTO turns(vault,actor,turn_key,submitted,prompt,user_key,answer_key)
                     VALUES(?,?,?,?,?,randomblob(16),randomblob(16))",
                    params![b.vault.0, b.actor, key, now, selected],
                )?;
                Outcome::Pending
            }
            Event::Stop {
                stop_hook_active: true,
                ..
            } => return Ok(Outcome::Replay),
            Event::Stop {
                last_assistant_message,
                ..
            } => {
                let Some((Some(prompt), _)) = prior else {
                    return Ok(Outcome::Gap);
                };
                if prompt != b.approved_prompt {
                    return Err(Error::Unavailable);
                }
                let answer = match (last_assistant_message.as_deref(), b.approved_answer) {
                    (Some(message), Some(expected)) => Some(select(message, expected)?),
                    _ => None,
                };
                tx.execute(
                    "UPDATE turns SET stopped=?, answer=?
                            WHERE vault=? AND actor=? AND turn_key=?",
                    params![now, answer, b.vault.0, b.actor, key],
                )?;
                Outcome::Sealed
            }
            Event::Interrupt => {
                tx.execute(
                    "INSERT INTO turns(vault,actor,turn_key,submitted,stopped,user_key,answer_key)
                     VALUES(?,?,?,?,?,randomblob(16),randomblob(16))
                     ON CONFLICT(vault,actor,turn_key) DO UPDATE SET stopped=excluded.stopped,
                         prompt=NULL,answer=NULL",
                    params![b.vault.0, b.actor, key, now, now],
                )?;
                Outcome::Interrupted
            }
        };
        tx.commit()?;
        Ok(outcome)
    }

    /// Independent delivery after Stop. Commit each segment and its job before
    /// clearing the private spool. Crash retries reuse destination-local keys.
    pub fn deliver(
        &self,
        b: &Binding,
        key: [u8; 16],
        db: &mut Ledger,
        permit: impl Fn(&VaultId, &str) -> bool,
    ) -> Result<Vec<Source>, Error> {
        let row = self
            .0
            .query_row(
                "SELECT prompt, answer, submitted, stopped, user_key, answer_key
             FROM turns WHERE vault=? AND actor=? AND turn_key=?
               AND stopped IS NOT NULL AND prompt IS NOT NULL",
                params![b.vault.0, b.actor, key],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, [u8; 16]>(4)?,
                        r.get::<_, [u8; 16]>(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((prompt, answer, start, end, user, assistant)) = row else {
            return Ok(vec![]);
        };
        if prompt != b.approved_prompt
            || answer
                .as_deref()
                .is_some_and(|s| Some(s) != b.approved_answer)
        {
            return Err(Error::Unavailable);
        }
        let mut receipts = Vec::new();
        for (speaker, text, observed_at, message_key) in [
            (Speaker::User, Some(prompt.as_str()), start, user),
            (Speaker::AssistantFinal, answer.as_deref(), end, assistant),
        ] {
            let Some(text) = text else { continue };
            let segment = Segment {
                destination: &b.vault,
                message_key,
                revision_key: [0; 16], // initial revision within this message
                parent: None,
                speaker,
                observed_at,
                excerpt: Approved::select(text, 0..text.len(), &[])?,
            };
            receipts.push(db.accept(b.actor, segment, &permit)?);
        }
        Ok(receipts)
    }

    pub fn acknowledge(&self, b: &Binding, key: [u8; 16]) -> Result<(), Error> {
        self.0.execute(
            "UPDATE turns SET prompt=NULL,answer=NULL
                        WHERE vault=? AND actor=? AND turn_key=? AND stopped IS NOT NULL",
            params![b.vault.0, b.actor, key],
        )?;
        Ok(())
    }
}

fn select<'a>(visible: &'a str, expected: &str) -> Result<&'a str, Error> {
    let mut matches = visible.lines().filter(|line| *line == expected);
    let line = matches.next().ok_or(Error::Invalid)?;
    if matches.next().is_some() {
        return Err(Error::Invalid);
    }
    Approved::select(line, 0..line.len(), &[])?;
    Ok(line)
}
