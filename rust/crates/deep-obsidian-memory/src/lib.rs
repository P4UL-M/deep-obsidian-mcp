//! Native memory sandbox. The host owns authentication and vault access.
mod extract;
mod fusion;
pub mod ledger;
mod vectors;
pub use extract::OpenAiExtractor;
pub use vectors::Encoder;
mod matcher;
pub use ledger::{NativeMemory, Outcome, Progress, Worker};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

mod recall;
pub use recall::*;

/// Stable server-issued identity, independent of mount aliases and principals.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct VaultId(pub String);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Source {
    pub source_id: String,
    pub revision: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoteRef {
    pub vault_id: VaultId,
    #[serde(rename = "ref")]
    pub handle: String,
    pub path: String,
    pub anchor: String,
    pub revision: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Decision,
    Preference,
    Observation,
    Procedure,
    Event,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Confirmed,
    Proposed,
    Disputed,
    Retracted,
}

/// Evidence for the lookup path only. This declaration did not author
/// the retrieved statement, which keeps its own sources and time interval.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AliasEvidence {
    pub source: Source,
    pub value: String,
    pub by: String,
    pub time: Timeline,
}

/// A user's explicit attribution, scoped to this fact's own source and
/// revision. Both IDs address selected assertions, never generated text.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CausalLink {
    pub cause_id: String,
    pub effect_id: String,
}

/// Independent evidence for one explicitly expressed ranking. The scope,
/// authenticated contributor and role are those of the containing fact.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreferenceReceipt {
    pub source: Source,
    pub time: Timeline,
    pub preferred: String,
    pub alternative: String,
    pub value: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceState {
    Reported,
    Repeated,
    Conflicting,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreferenceObservation {
    pub id: String,
    pub context: String,
    pub state: PreferenceState,
    pub evidence: Vec<PreferenceReceipt>,
}

/// A user explicitly cited one other approved turn. The witness comes
/// from the reporting fact's own revision. The cited fact keeps its own
/// attribution, status, interval and receipt. No recursive traversal.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Citation {
    pub kind: Relation,
    pub proof: String,
    pub target: Box<Fact>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    CausedBy,
    After,
    Before,
    RefersTo,
}

/// A validated assertion. Providers cannot attach note data.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Fact {
    pub id: String,
    pub vault_id: VaultId,
    pub kind: Kind,
    pub value: String,
    pub status: Status,
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contributor_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preference: Option<PreferenceObservation>,
    pub sources: Vec<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias_evidence: Option<AliasEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub causal_link: Option<CausalLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation: Option<Citation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_group: Option<String>,
    #[serde(default)]
    pub time: Timeline,
}

/// UTC Unix seconds. Intervals are half-open in both dimensions.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Timeline {
    pub recorded_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_until: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct Query {
    pub query: String,
    pub project_id: Option<String>,
    pub valid_at: i64,
    pub known_at: i64,
}

pub struct Page {
    pub facts: Vec<Fact>,
    pub partial: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("fact provider unavailable")]
pub struct Unavailable;

/// One pre-authorized vault per request. Never return passages or remote errors.
#[async_trait]
pub trait FactProvider: Sync {
    async fn recall(
        &self,
        vault: &VaultId,
        query: &Query,
        limit: usize,
    ) -> Result<Page, Unavailable>;
}
