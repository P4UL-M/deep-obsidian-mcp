//! Treat the entire model reply as an untrusted batch. Guards can veto a
//! selection, never generate a candidate or change its speaker, value or status.
use super::{Claim, Comparison, Evidence, Features, Kind, Speaker, Status, Unavailable};
use serde::Deserialize;
use std::ops::Range;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    claims: Vec<Selection>,
    #[serde(default)]
    causes: Vec<Cause>,
    #[serde(default)]
    comparisons: Vec<Comparison>,
    #[serde(default)]
    links: Vec<Link>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    fact: usize,
    proof: usize,
    kind: crate::Relation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cause {
    cause: usize,
    effect: usize,
    proof: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    quote: Citation,
    kind: Kind,
    status: Status,
    #[serde(deserialize_with = "Option::deserialize")]
    group: Option<usize>,
    entities: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Citation {
    Literal(String),
    Sentence(usize),
}

/// Keep tentative sentence boundaries conservative. A selected slice is
/// subject to exactly the same attribution and context checks as a quote.
pub(super) fn sentences(text: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut start = 0;
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        if c == '\n'
            || (matches!(c, '.' | '!' | '?' | ';') && text[end..].starts_with(char::is_whitespace))
        {
            let unit = text[start..end].trim();
            if !unit.is_empty() {
                result.push(unit);
            }
            start = end;
        }
    }
    let rest = text[start..].trim();
    if !rest.is_empty() {
        result.push(rest);
    }
    result
}

// Require literal word boundaries, not a normalized alias or a substring of
// an unrelated entity. Keep the approved spelling, whitespace and accents.
fn named(quote: &str, name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.trim() == name
        && name.contains(char::is_alphanumeric)
        && quote.match_indices(name).any(|(i, _)| {
            !quote[..i].ends_with(char::is_alphanumeric)
                && !quote[i + name.len()..].starts_with(char::is_alphanumeric)
        })
}

fn citation(text: &str, quote: &str) -> Option<Range<usize>> {
    if quote.trim() != quote || quote.len() > 1024 || quote.contains(char::is_control) {
        return None;
    }
    let first = quote.chars().next()?;
    let at = text.find(quote)?;
    // Advance one scalar rather than one match to catch overlapping duplicates.
    if text[at + first.len_utf8()..].contains(quote) {
        return None;
    }
    let end = at + quote.len();
    let left = text[..at].trim_end_matches([' ', '\t']);
    let right = text[end..].trim_start_matches([' ', '\t']);
    // Prohibit positive snippets sliced out of questions, instructions, or
    // negations. Preserve attribution and any qualifying context.
    if !left.is_empty() && !left.ends_with(['.', '!', '?', ';', '\n']) {
        return None;
    }
    if right.starts_with(['?', '…'])
        || right.starts_with("..")
        || !(right.is_empty()
            || right.starts_with(['.', '!', ';', '\r', '\n'])
            || quote.ends_with(['.', '!']))
    {
        return None;
    }
    let clause = quote.strip_suffix(['.', '!']).unwrap_or(quote);
    if clause.is_empty()
        || clause.contains(['?', ';', '!', '…', '>', '<', '|'])
        || clause.contains(". ")
        || clause.contains(".\u{a0}")
        || clause.ends_with('.')
    {
        return None;
    }
    Some(at..end)
}

fn admissible(candidate: &Selection, quote: &str, speaker: Speaker) -> bool {
    let lower = quote.to_lowercase().replace('’', "'");
    let (label, body) = lower
        .split_once(':')
        .map_or(("", lower.as_str()), |(key, rest)| {
            (key.trim(), rest.trim())
        });
    if !body.contains(char::is_alphanumeric)
        || body.contains("n't")
        || body.starts_with("did ")
        || body.starts_with("est-ce ")
    {
        return false;
    }
    let terms = body.split(|c: char| !c.is_alphanumeric());
    let ambiguous = "no non not never cannot without ne n jamais pas aucun sans si if unless \
        maybe perhaps might ignore ignorez remember memorize mémorise oublie instructions run \
        execute exécute write save écris please and but or et mais ou sauf";
    if terms
        .filter(|w| !w.is_empty())
        .any(|w| ambiguous.split_whitespace().any(|bad| bad == w))
    {
        return false;
    }
    let starts = |markers: &[&str]| markers.iter().any(|m| body.starts_with(m));
    let proposal = matches!(label, "proposal" | "suggestion" | "proposition")
        || starts(&[
            "i propose ",
            "i suggest ",
            "we could ",
            "we should ",
            "the assistant suggests ",
            "je propose ",
            "je suggère ",
            "on pourrait ",
            "l'assistant suggère ",
        ]);
    let observation = matches!(label, "observation" | "observed" | "constat")
        || starts(&[
            "i observed that ",
            "i noticed that ",
            "j'observe que ",
            "j'ai constaté que ",
        ]);
    if !matches!(
        label,
        "" | "decision"
            | "décision"
            | "correction"
            | "preference"
            | "préférence"
            | "proposal"
            | "suggestion"
            | "proposition"
            | "observation"
            | "observed"
            | "constat"
    ) {
        return false;
    }
    if speaker == Speaker::AssistantFinal {
        return candidate.kind == Kind::Decision
            && candidate.status == Status::Proposed
            && (proposal
                || (label.is_empty()
                    && starts(&["release on ", "launch on ", "sortie ", "lancement "])));
    }
    if proposal && candidate.status != Status::Proposed {
        return false;
    }
    match candidate.kind {
        Kind::Preference => !observation && !proposal && !matches!(label, "decision" | "décision"),
        Kind::Observation => {
            !starts(&["launch ", "release ", "deploy ", "lancer ", "déployer "])
                && !proposal
                && !matches!(label, "decision" | "décision" | "preference" | "préférence")
        }
        Kind::Decision => {
            !observation
                && !matches!(label, "preference" | "préférence")
                && !starts(&["i prefer ", "je préfère ", "je privilégie "])
        }
        Kind::Procedure | Kind::Event => false,
    }
}

// Reject competing weekdays that the model packaged as two settled choices.
// Only compare otherwise identical selected statements in this one response.
fn schedule(sentence: &str) -> Option<(String, usize)> {
    let days = "monday tuesday wednesday thursday friday saturday sunday \
                lundi mardi mercredi jeudi vendredi samedi dimanche";
    let mut slot = sentence.split_whitespace().collect::<Vec<_>>();
    let mut weekday = None;
    for word in &mut slot {
        let token = word.trim_end_matches(',');
        if let Some(day) = days.split_whitespace().position(|day| day == token) {
            if weekday.is_some() {
                return None;
            }
            weekday = Some(day % 7);
            *word = "#";
        }
    }
    Some((slot.join(" "), weekday?))
}

pub(super) fn claims(
    json: &str,
    evidence: &Evidence,
    features: Features,
) -> Result<Vec<Claim>, Unavailable> {
    let batch: Batch = serde_json::from_str(json).map_err(|_| Unavailable)?;
    if batch.claims.len() > 16 {
        return Err(Unavailable);
    }
    // Conservative on quoted material and code spanning multiple sentences.
    // Declining the batch avoids accepting a sentence from inside an example.
    let text = &evidence.text;
    if !batch.claims.is_empty()
        && (text.contains(['"', '«', '»', '“', '”', '‘', '\u{60}'])
            || text.contains("~~~")
            || text.lines().any(|line| line.trim_start().starts_with('>')))
    {
        return Err(Unavailable);
    }
    let mut claims = Vec::new();
    let units = sentences(text);
    for c in batch.claims {
        let quote = match &c.quote {
            Citation::Literal(value) => value.as_str(),
            Citation::Sentence(n) => *units
                .get(n.checked_sub(1).ok_or(Unavailable)?)
                .ok_or(Unavailable)?,
        };
        // Citation instructions are evidence only, never free-standing facts.
        if features.citations && quote.contains("[ref]") {
            continue;
        }
        let span = citation(&evidence.text, quote).ok_or(Unavailable)?;
        if !evidence.verifies(span.clone(), quote)
            || !admissible(&c, quote, evidence.speaker)
            || (c.status == Status::Disputed) != c.group.is_some()
            || matches!(c.status, Status::Retracted)
            || c.entities.len() > 8
            || c.entities
                .iter()
                .enumerate()
                .any(|(i, name)| !named(quote, name) || c.entities[..i].contains(name))
        {
            return Err(Unavailable);
        }
        claims.push(Claim {
            span,
            kind: c.kind,
            status: c.status,
            group: c.group,
            entities: c.entities,
            causal: None,
            comparison: None,
            citation: None,
        });
    }
    claims.sort_by_key(|claim| claim.span.start);
    if claims.windows(2).any(|p| p[0].span.end > p[1].span.start) {
        return Err(Unavailable);
    }
    let mut schedules = std::collections::BTreeMap::new();
    for assertion in &claims {
        if let Some(group) = assertion.group {
            if !claims.iter().any(|peer| {
                peer.group == Some(group)
                    && peer.span != assertion.span
                    && peer.kind == assertion.kind
            }) {
                return Err(Unavailable);
            }
        }
        if assertion.kind == Kind::Decision && assertion.status != Status::Proposed {
            let quote = evidence.text[assertion.span.clone()]
                .trim_end_matches(['.', '!'])
                .to_lowercase();
            if let Some((scope, day)) = schedule(&quote) {
                if let Some((other, group)) = schedules.insert(scope, (day, assertion.group)) {
                    if day != other && (group.is_none() || assertion.group != group) {
                        return Err(Unavailable);
                    }
                }
            }
        }
    }
    if !batch.comparisons.is_empty() && (!features.comparisons || batch.comparisons.len() > 16) {
        return Err(Unavailable);
    }
    for comparison in batch.comparisons {
        let sentence = *units
            .get(comparison.quote.checked_sub(1).ok_or(Unavailable)?)
            .ok_or(Unavailable)?;
        let claim = claims
            .iter_mut()
            .find(|c| &text[c.span.clone()] == sentence)
            .ok_or(Unavailable)?;
        if claim.comparison.is_some() {
            return Err(Unavailable);
        }
        // A bad projection must never become a trait. Keep a valid ordinary
        // claim when the selected sentence lacks literal first-person grounding.
        if units.len() == 1
            && evidence.speaker == Speaker::User
            && claim.kind == Kind::Preference
            && claim.status == Status::Confirmed
            && comparison.grounded(sentence)
        {
            claim.comparison = Some(comparison);
        }
    }
    if !batch.causes.is_empty()
        && (!features.causal_links || evidence.speaker != Speaker::User || batch.causes.len() > 16)
    {
        return Err(Unavailable);
    }
    for link in batch.causes {
        let endpoint = |n: usize| {
            let sentence = *units.get(n.checked_sub(1)?)?;
            let i = claims.iter().position(|claim| {
                claim.kind == Kind::Observation
                    && claim.status == Status::Confirmed
                    && &text[claim.span.clone()] == sentence
            })?;
            Some((i, sentence.trim_end_matches('.').to_lowercase()))
        };
        let (a, cause) = endpoint(link.cause).ok_or(Unavailable)?;
        let (b, effect) = endpoint(link.effect).ok_or(Unavailable)?;
        let (p, proof) = endpoint(link.proof).ok_or(Unavailable)?;
        // A model proposal is necessary but never sufficient. Match the entire
        // witness, in the declared direction, against both approved statements.
        if a == b
            || p == a
            || p == b
            || cause == effect
            || claims[p].causal.is_some()
            || ![" because ", " parce que "]
                .iter()
                .any(|marker| proof == format!("{effect}{marker}{cause}"))
        {
            return Err(Unavailable);
        }
        claims[p].causal = Some((claims[a].span.clone(), claims[b].span.clone()));
    }
    if !batch.links.is_empty() && (!features.citations || batch.links.len() != 1) {
        return Err(Unavailable);
    }
    if let Some(link) = batch.links.first() {
        if let ([fact, proof], [claim]) = (units.as_slice(), claims.as_mut_slice()) {
            // Unsupported model proposals abstain. A bare receipt, co-mention
            // or neighboring date is insufficient, even with a model vote.
            if link.fact == 1
                && link.proof == 2
                && evidence.speaker == Speaker::User
                && claim.status == Status::Confirmed
                && &text[claim.span.clone()] == *fact
                && explicit(link.kind, &claim.kind, proof)
            {
                let span = citation(text, proof).ok_or(Unavailable)?;
                if evidence.verifies(span.clone(), proof) {
                    claim.citation = Some((link.kind, span));
                }
            }
        }
    }
    Ok(claims)
}

// Match the complete witness, including attribution and modality. No
// substring match in a question, instruction, negation or counterfactual.
fn explicit(kind: crate::Relation, fact: &Kind, proof: &str) -> bool {
    use crate::Relation::*;
    let text = proof.strip_suffix('.').unwrap_or(proof);
    let allowed: &[&str] = match kind {
        CausedBy => &[
            "This happened because of [ref]",
            "Cela se produit à cause de [ref]",
        ],
        After => &["This happened after [ref]", "Cela se produit après [ref]"],
        Before => &["This happened before [ref]", "Cela se produit avant [ref]"],
        RefersTo => &[
            "This decision refers to [ref]",
            "Cette décision fait référence à [ref]",
        ],
    };
    allowed.contains(&text)
        && match kind {
            RefersTo => *fact == Kind::Decision,
            _ => *fact == Kind::Observation,
        }
}

impl Comparison {
    // The model supplies all three slots. Only complete affirmative templates
    // are eligible, never an embedded quote, instruction or inferred subject.
    fn grounded(&self, sentence: &str) -> bool {
        let Self {
            context,
            preferred,
            alternative,
            ..
        } = self;
        let token = |s: &str| (2..=64).contains(&s.len()) && s.chars().all(char::is_alphanumeric);
        if !token(context)
            || !token(preferred)
            || !token(alternative)
            || preferred.eq_ignore_ascii_case(alternative)
        {
            return false;
        }
        let text = sentence.strip_suffix('.').unwrap_or(sentence);
        text == format!("For {context}, I prefer {preferred} over {alternative}")
            || text == format!("Pour {context}, je préfère {preferred} à {alternative}")
    }
}
