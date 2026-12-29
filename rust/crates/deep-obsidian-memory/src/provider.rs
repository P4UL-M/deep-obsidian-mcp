//! Offline Hindsight 1.3.2 experiment. No network client or service registration.
//! Only the ledger can attest an immutable revision or bind an extracted unit.
use crate::{Fact, FactProvider, Page, Query, Source, Unavailable, VaultId};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

/// A single approved, sealed segment, never an entire session. The source
/// revision is an opaque 128-bit nonce, unique across banks and never reused.
pub struct Segment<'a> {
    pub source: &'a Source,
    pub speaker: &'a str,
    pub text: &'a str,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Outcome {
    Pending,
    Completed,
    Failed,
    Unknown,
}

/// The caller journals intent before submitting. A lost acknowledgement must
/// be reconciled via outcome and candidates before any retry.
#[async_trait]
pub trait Delivery: Sync {
    async fn retain(&self, vault: &VaultId, segment: &Segment<'_>) -> Result<(), Unavailable>;
    async fn outcome(&self, vault: &VaultId, source: &Source) -> Result<Outcome, Unavailable>;
    async fn candidates(&self, vault: &VaultId, source: &Source) -> Result<Vec<Unit>, Unavailable>;
    async fn erase(&self, vault: &VaultId, source: &Source) -> Result<(), Unavailable>;
}

/// Untrusted candidate for background validation. Never a source of authority.
#[derive(Deserialize)]
pub struct Unit {
    pub id: String,
    pub document_id: String,
    pub text: String,
    #[serde(rename = "type", alias = "fact_type")]
    pub kind: String,
    pub chunk_id: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(alias = "source_memory_ids")]
    source_fact_ids: Option<Vec<String>>,
    attachments: Option<Value>,
}

impl Unit {
    /// Compare the old and new list snapshots after a bank restore. Remote unit
    /// IDs and embeddings can change. Return a candidate for renewed validation,
    /// never a verified binding or an authorization decision.
    pub fn unique_candidate<'a>(&self, restored: &'a [Unit]) -> Option<&'a Unit> {
        if !self.raw() {
            return None;
        }
        let mut matches = restored.iter().filter(|u| {
            u.raw()
                && u.document_id == self.document_id
                && u.kind == self.kind
                && u.text == self.text
        });
        let candidate = matches.next()?;
        matches.next().is_none().then_some(candidate)
    }

    fn raw(&self) -> bool {
        !self.id.is_empty()
            && !self.text.trim().is_empty()
            && matches!(self.kind.as_str(), "world" | "experience")
            && self.source_fact_ids.as_ref().is_none_or(Vec::is_empty)
            && self.attachments.is_none()
            && self.state.as_deref().is_none_or(|s| s == "valid")
            && valid_revision(&self.document_id)
    }
}

/// Check the active generation, exact extraction, evidence spans, attribution,
/// temporal semantics and local erasure barrier before yielding the local fact.
/// Return None for missing, ambiguous or stale mappings.
pub trait VerifiedFacts: Sync {
    fn resolve(&self, vault: &VaultId, unit: &Unit) -> Option<Fact>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Get,
    Post,
    Delete,
}

/// Trial seam for recording synthetic wire traffic. A future transport must
/// bound the body before parsing, isolate banks and map errors to Unavailable.
#[async_trait]
pub trait Transport: Sync {
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Unavailable>;
}

pub struct Hindsight<T, M> {
    pub transport: T,
    pub mappings: M,
}

// Only canonical stable server IDs, never paths, mount aliases or user input.
fn bank(vault: &VaultId) -> Result<String, Unavailable> {
    if vault.0.is_empty()
        || vault.0.len() > 64
        || !vault
            .0
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(Unavailable);
    }
    Ok(format!("v-{}", vault.0))
}

fn valid_revision(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

// Hindsight deduplicates by operation UUID and bank, not by payload. Format
// the ledger's random revision once, without losing any of its 128 bits.
fn operation(source: &Source) -> Result<String, Unavailable> {
    let r = &source.revision;
    if !valid_revision(r) {
        return Err(Unavailable);
    }
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &r[..8],
        &r[8..12],
        &r[12..16],
        &r[16..20],
        &r[20..]
    ))
}

#[async_trait]
impl<T: Transport, M: Sync> Delivery for Hindsight<T, M> {
    async fn retain(&self, vault: &VaultId, segment: &Segment<'_>) -> Result<(), Unavailable> {
        let bank = bank(vault)?;
        let id = operation(segment.source)?;
        if segment.text.trim().is_empty()
            || segment.speaker.trim().is_empty()
            || segment.text.contains('\0')
            || segment.speaker.contains('\0')
        {
            return Err(Unavailable);
        }
        let body = json!({
            "async": true, "operation_id": id,
            "items": [{
                "content": segment.text,
                "context": segment.speaker,
                "document_id": segment.source.revision,
                "timestamp": "unset"
            }]
        });
        let receipt = self
            .transport
            .request(
                Method::Post,
                &format!("/v1/default/banks/{bank}/memories"),
                Some(body),
            )
            .await?;
        if receipt["success"] != true
            || receipt["bank_id"] != bank
            || receipt["items_count"] != 1
            || receipt["async"] != true
            || receipt["operation_id"] != id
            || !receipt["operation_ids"].is_null()
        {
            return Err(Unavailable);
        }
        Ok(())
    }

    async fn outcome(&self, vault: &VaultId, source: &Source) -> Result<Outcome, Unavailable> {
        let id = operation(source)?;
        let reply = self
            .transport
            .request(
                Method::Get,
                &format!("/v1/default/banks/{}/operations/{id}", bank(vault)?),
                None,
            )
            .await?;
        if reply["operation_id"] != id
            || (reply["status"] != "not_found" && reply["operation_type"] != "batch_retain")
        {
            return Err(Unavailable);
        }
        match reply["status"].as_str() {
            Some("pending" | "processing") => Ok(Outcome::Pending),
            Some("completed") => Ok(Outcome::Completed),
            Some("cancelled" | "failed") => Ok(Outcome::Failed),
            Some("not_found") => Ok(Outcome::Unknown),
            _ => Err(Unavailable),
        }
    }

    async fn candidates(&self, vault: &VaultId, source: &Source) -> Result<Vec<Unit>, Unavailable> {
        operation(source)?;
        let reply = self
            .transport
            .request(
                Method::Get,
                &format!(
                    "/v1/default/banks/{}/memories/list?document_id={}&limit=100",
                    bank(vault)?,
                    source.revision
                ),
                None,
            )
            .await?;
        let items: Vec<Unit> =
            serde_json::from_value(reply["items"].clone()).map_err(|_| Unavailable)?;
        // A bounded segment must fit one page. Never attest a truncated mapping.
        if reply["total"] != items.len()
            || reply["offset"] != 0
            || items.len() > 100
            || items.iter().any(|u| {
                !u.raw() || u.document_id != source.revision || u.state.as_deref() != Some("valid")
            })
        {
            return Err(Unavailable);
        }
        Ok(items)
    }

    async fn erase(&self, vault: &VaultId, source: &Source) -> Result<(), Unavailable> {
        operation(source)?;
        let reply = self
            .transport
            .request(
                Method::Delete,
                &format!(
                    "/v1/default/banks/{}/documents/{}",
                    bank(vault)?,
                    source.revision
                ),
                None,
            )
            .await?;
        if reply["success"] != true
            || reply["document_id"] != source.revision
            || !reply["memory_units_deleted"].is_u64()
        {
            return Err(Unavailable);
        }
        Ok(())
    }
}

#[async_trait]
impl<T: Transport, M: VerifiedFacts> FactProvider for Hindsight<T, M> {
    async fn recall(
        &self,
        vault: &VaultId,
        query: &Query,
        limit: usize,
    ) -> Result<Page, Unavailable> {
        if limit == 0 {
            return Err(Unavailable);
        }
        let body = json!({
            "query": query.query, "types": ["world", "experience"], "max_tokens": 1024,
            "trace": false, "include": {"entities": null, "chunks": null, "source_facts": null}
        });
        let reply = self
            .transport
            .request(
                Method::Post,
                &format!("/v1/default/banks/{}/memories/recall", bank(vault)?),
                Some(body),
            )
            .await?;
        if reply
            .as_object()
            .ok_or(Unavailable)?
            .iter()
            .any(|(key, value)| match key.as_str() {
                "results" => false,
                "source_facts_truncated" => !(value.is_null() || value == false),
                "entities" | "trace" | "source_facts" | "chunks" => !value.is_null(),
                _ => true,
            })
        {
            return Err(Unavailable);
        }
        let results = reply["results"].as_array().ok_or(Unavailable)?;
        let mut facts = vec![];
        // No pagination or exhaustive flag in 1.3.2. The token-limited result
        // can omit candidates even when fewer than 'limit' were returned.
        for value in results.iter().take(limit) {
            let unit: Unit = serde_json::from_value(value.clone()).map_err(|_| Unavailable)?;
            // The list endpoint is explicitly extensible, recall is closed.
            // Accept the pinned ranking fields but never serialize remote text,
            // metadata, context, scores or entity names as local assertions.
            if !unit.raw()
                || value.as_object().ok_or(Unavailable)?.keys().any(|k| {
                    !matches!(
                        k.as_str(),
                        "id" | "document_id"
                            | "text"
                            | "type"
                            | "chunk_id"
                            | "entities"
                            | "context"
                            | "occurred_start"
                            | "occurred_end"
                            | "mentioned_at"
                            | "metadata"
                            | "tags"
                            | "source_fact_ids"
                            | "proof_count"
                            | "scores"
                            | "attachments"
                    )
                })
            {
                return Err(Unavailable);
            }
            if let Some(fact) = self.mappings.resolve(vault, &unit) {
                if fact.vault_id != *vault
                    || !fact.sources.iter().any(|s| s.revision == unit.document_id)
                {
                    return Err(Unavailable);
                }
                if fact.matches_query(query) {
                    facts.push(fact);
                }
            }
        }
        Ok(Page {
            facts,
            partial: true,
        })
    }
}
