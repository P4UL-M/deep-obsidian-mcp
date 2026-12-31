//! Candidate selection and ranking use the same lexical forms in every vault.
//! The FTS query is deliberately broader than the evidence test below.
use std::collections::HashMap;

struct Term {
    literal: String,
    weight: usize,
}

pub(crate) struct Matcher {
    terms: Vec<Term>,
    by_root: HashMap<String, usize>,
    identifiers: Vec<Vec<String>>,
}

// SQL unicode61 remove_diacritics 2 folds the common Latin accents, but
// preserves œ. The SQL filter below includes both spellings of that ligature.
fn letter(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '\u{0300}'..='\u{036f}')
}

fn words(input: &str) -> impl Iterator<Item = (&str, String)> + '_ {
    input
        .split(|c| !letter(c))
        .filter(|s| !s.is_empty())
        .map(|word| {
            let mut folded = String::with_capacity(word.len());
            for c in word.chars().flat_map(char::to_lowercase) {
                let letter = match c {
                    '\u{0300}'..='\u{036f}' => continue,
                    'à' | 'â' | 'ä' | 'á' | 'ã' | 'å' => 'a',
                    'ç' => 'c',
                    'é' | 'è' | 'ê' | 'ë' => 'e',
                    'ï' | 'î' | 'ì' | 'í' => 'i',
                    'ñ' => 'n',
                    'ô' | 'ö' | 'ò' | 'ó' | 'õ' => 'o',
                    'ù' | 'û' | 'ü' | 'ú' => 'u',
                    'ÿ' | 'ý' => 'y',
                    'œ' => {
                        folded.push('o');
                        'e'
                    }
                    'ς' => 'σ',
                    _ => c,
                };
                folded.push(letter);
            }
            (word, folded)
        })
        .filter(|(_, w)| !w.is_empty())
}

// Question framing, articles, pronouns and auxiliaries are not evidence.
const FILLER: &str = "
    a an am and are as at be been by can could did do does for from had has have
    how i in into is it its me my of on or our please tell that the their there
    these this to us was we were what when where which who why will with would you your
    ai au aux avec c ce ces cette comment dans d de des du elle en est et ete fait
    il ils je la le les leur l ma mes mon nous on ou par pour peux quel quelle
    quelles quels qui quoi qu que quand s sa se ses son sont sur t tu un une vos vous
";

fn informative(original: &str) -> bool {
    // Remove stop words before accent folding: content in one language can
    // fold onto an article in the other.
    original.chars().count() > 1
        && !FILLER
            .split_whitespace()
            .any(|w| original.eq_ignore_ascii_case(w))
}

// Conservative suffix families. A prefix is only enough to fetch a candidate:
// both forms must reduce to the same key before either receives points.
fn root(word: &str) -> &str {
    if !word.bytes().all(|b| b.is_ascii_lowercase()) {
        return word;
    }
    let base = word
        .strip_suffix('s')
        .filter(|_| word.len() > 4 && !word.ends_with("ss"))
        .unwrap_or(word);
    for suffix in ["ement", "ment", "ation", "ing", "ed", "ee", "er", "e"] {
        if let Some(prefix) = base.strip_suffix(suffix).filter(|s| s.len() >= 4) {
            // Alternation between -oy and -oi before inflection.
            return alternation(prefix);
        }
    }
    alternation(base)
}

fn alternation(base: &str) -> &str {
    if base.len() >= 6 && (base.ends_with("oy") || base.ends_with("oi")) {
        return &base[..base.len() - 1];
    }
    base
}

impl Matcher {
    pub(crate) fn new(query: &str) -> Self {
        let mut terms = Vec::new();
        let mut by_root = HashMap::new();
        let mut identifiers = Vec::new();
        for group in query.split(|c| !letter(c) && !matches!(c, '-' | '_' | '.')) {
            let parts: Vec<_> = words(group).take(32).collect();
            // Keep component boundaries, so PR-42 cannot hit PR-420 or BUG-42.
            let identifier = group.chars().any(char::is_numeric);
            for (original, word) in &parts {
                if terms.len() == 32 {
                    break;
                }
                if !identifier && !informative(original) {
                    continue;
                }
                let index = terms.len();
                by_root.entry(root(word).to_owned()).or_insert_with(|| {
                    // Comparable across vaults without pooling document frequencies.
                    // Length and digit runs are specificity priors, not corpus IDF.
                    let weight = 12 + word.chars().count().min(12) * 3;
                    terms.push(Term {
                        literal: word.clone(),
                        weight,
                    });
                    index
                });
            }
            if identifier && !parts.is_empty() {
                let key = parts.into_iter().map(|(_, word)| word).collect();
                if !identifiers.contains(&key) {
                    identifiers.push(key);
                }
            }
            if terms.len() >= 32 {
                break;
            }
        }
        Self {
            terms,
            by_root,
            identifiers,
        }
    }

    /// Quote each prefix as "token"* and OR them in a bound FTS5 MATCH
    /// parameter. An empty set means no candidates. Never expose raw query syntax.
    pub(crate) fn terms(&self) -> Vec<String> {
        let mut prefixes = Vec::new();
        for term in &self.terms {
            let prefix = root(&term.literal);
            if let Some((before, after)) = prefix.split_once("oe") {
                // A later pair may itself have either spelling.
                let tail = after.split("oe").next().unwrap();
                prefixes.push(format!("{before}oe{tail}"));
                prefixes.push(format!("{before}œ{tail}"));
            } else {
                prefixes.push(prefix.to_string());
            }
        }
        prefixes
    }

    /// Fuzzy expansion must never override a concrete identifier or
    /// turn an all-filler question into an open-ended dump.
    pub(super) fn allows_expansion(&self) -> bool {
        !self.terms.is_empty() && self.identifiers.is_empty()
    }

    pub(crate) fn score(&self, value: &str) -> Option<usize> {
        if self.terms.is_empty() {
            return None;
        }
        let tokens: Vec<_> = words(value).collect();
        let codes = self
            .identifiers
            .iter()
            .filter(|code| {
                tokens
                    .windows(code.len())
                    .any(|window| window.iter().map(|(_, word)| word).eq(code.iter()))
            })
            .count();
        if !self.identifiers.is_empty() && codes == 0 {
            return None;
        }
        let count = self.terms.len();
        let mut strength = vec![0; count];
        let mut edges = vec![0; count];
        let mut last = vec![None; count];
        for (position, (original, word)) in tokens.iter().enumerate() {
            let Some(&i) = self.by_root.get(root(word)) else {
                continue;
            };
            if self.identifiers.is_empty() && !informative(original) {
                continue;
            }
            let term = &self.terms[i];
            strength[i] = strength[i].max(term.weight + if word == &term.literal { 6 } else { 0 });
            // Every distinct term and each query bigram contributes at most once.
            // Look both ways so a reversed but tight match beats scattered words.
            for j in [i.checked_sub(1), (i + 1 < count).then_some(i + 1)]
                .into_iter()
                .flatten()
            {
                if let Some(previous) = last[j] {
                    let distance = position - previous;
                    let bonus = if distance == 1 && j < i {
                        20
                    } else {
                        12usize.saturating_sub(distance * 2)
                    };
                    let edge = i.max(j);
                    edges[edge] = edges[edge].max(bonus);
                }
            }
            last[i] = Some(position);
        }
        let evidence = strength.iter().sum::<usize>();
        (evidence != 0).then(|| evidence + edges.iter().sum::<usize>() + 80 * codes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn folds_case_accents_elision_combining_marks_and_non_latin_words() {
        for (query, value) in [
            ("À quelle ÉCOLE va-t-elle ?", "L’école est ouverte."),
            ("COEUR", "Le cœur du dossier."),
            ("cœur", "COEUR"),
            ("Échéances", "Echeance reportée"),
            ("ΑΘΗΝΑΣ", "Αθηνας"),
            ("東京", "大阪、東京"),
        ] {
            assert!(Matcher::new(query).score(value).is_some(), "{query}");
        }
    }

    #[test]
    fn noisy_terms_and_arbitrary_substrings_never_supply_evidence() {
        for (query, value) in [
            ("Who is the architect?", "The author is here."),
            ("Quels sont les cahiers ?", "Quels sont les livres ?"),
            ("and OR \"* : ()", "operators"),
            ("art", "cartographie"),
            ("alpha", "alphabet"),
            ("backup", "backupsomething"),
            ("🙂", "🙂"),
        ] {
            assert_eq!(Matcher::new(query).score(value), None, "{query}");
        }
        let empty = Matcher::new("de la the");
        assert!(empty.terms().is_empty());
        assert!(!empty.allows_expansion());
        let overlap = Matcher::new("thé");
        assert!(overlap.score("du thé").is_some());
        assert!(overlap.score("the article").is_none());
    }

    #[test]
    fn exact_terms_beat_inflections_and_more_coverage_beats_repetition() {
        let q = Matcher::new("les déploiements");
        assert!(q.score("Déploiements").unwrap() > q.score("déployer").unwrap());
        for form in ["déployées", "deployment", "DEPLOYED", "deploying"] {
            assert!(q.score(form).is_some(), "{form}");
        }
        let q = Matcher::new("notes sauvegardées");
        assert!(q.score("sauvegarder").unwrap() > q.score("notes").unwrap());
        assert_eq!(q.score("notes"), q.score("notes notes notes"));
        assert!(q.score("Sauvegarde des notes").unwrap() > q.score("sauvegardées").unwrap());
    }

    #[test]
    fn tight_ordered_expression_beats_reversal_then_scattered_terms() {
        let q = Matcher::new("rate limit");
        let ordered = q.score("Apply a rate limit").unwrap();
        let backward = q.score("limit rate").unwrap();
        let distant = q.score("rate one two three four five six limit").unwrap();
        assert!(ordered > backward && backward > distant);
        assert!(q.score("rate limit rate limit").unwrap() == ordered);
    }

    #[test]
    fn an_explicit_identifier_must_match_at_component_boundaries() {
        let q = Matcher::new("status of PR-42");
        for wrong in ["status PR-420", "status BUG-42", "status PR 7 42", "status"] {
            assert_eq!(q.score(wrong), None);
        }
        assert!(!q.allows_expansion());
        assert!(q.score("PR_42").is_some());
        assert!(q.score("PR 42 status") > q.score("PR 42"));
        assert_eq!(Matcher::new("v1.2.3").score("v1.2.30"), None);
        assert_eq!(Matcher::new("A-42").score("B-42"), None);
        assert_eq!(Matcher::new("ABC12").score("ABC123"), None);
    }

    #[test]
    fn accepted_facts_survive_the_sqlite_prefix_filter() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE VIRTUAL TABLE facts USING fts5(value, tokenize='unicode61 remove_diacritics 2')").unwrap();
        for (query, value) in [
            ("Quel est le déploiement ?", "Deployed"),
            ("OR NEAR * \" migration:beta", "MIGRATIONS"),
            ("cœur", "Le coeur."),
            ("coeur", "Le cœur."),
            ("v1.2.3", "V1.2.3"),
            ("Élève", "ÉLÈVES"),
            ("ΑΘΗΝΑΣ", "Αθηνας"),
            ("PR-42", "pr 42"),
            ("東京", "大阪、東京"),
        ] {
            let matcher = Matcher::new(query);
            assert!(matcher.score(value).is_some(), "{query}");
            let terms = matcher.terms();
            assert!(terms
                .iter()
                .all(|term| !term.is_empty() && term.chars().all(char::is_alphanumeric)));
            let expression = terms
                .iter()
                .map(|t| format!("\"{t}\"*"))
                .collect::<Vec<_>>()
                .join(" OR ");
            db.execute("INSERT INTO facts(value) VALUES (?1)", [value])
                .unwrap();
            let found: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM facts WHERE facts MATCH ?1)",
                    [expression],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(found, "{query}");
            db.execute("DELETE FROM facts", []).unwrap();
        }
    }
}
