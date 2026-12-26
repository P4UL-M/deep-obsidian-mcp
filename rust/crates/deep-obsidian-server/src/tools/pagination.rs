//! Live pagination. The frontier represents consumed work, including non-matches.
//! Never advance it over a lookahead key or an indivisible matching line.
use std::time::{Duration, Instant};

use deep_obsidian_backend::{
    router::literal_glob_prefix,
    scan,
    virtual_grep::{GlobFilter, LineMatcher},
    GrepSubmatch,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::*;
use crate::cursors::Binding;

const TIME: Duration = Duration::from_secs(30);
const MAX_READ: usize = 32 * 1024 * 1024;
const MAX_OUTPUT: usize = 2 * 1024 * 1024;
const MAX_LINE: usize = 128 * 1024;
const MAX_LINES: usize = 32768;
const CAPACITY: &str = "scan_capacity: one line, context or note exceeds the scan budget. Narrow the glob, pattern or context.";
const TIMEOUT: &str = "scan_timeout: retry this page or narrow the search";

#[derive(Default, Serialize, Deserialize)]
struct Frontier {
    mount: usize,
    path: String,
    inside: Option<Position>,
    missing: std::collections::BTreeSet<String>,
    candidates: std::collections::BTreeMap<usize, usize>,
    skipped: bool,
}

#[derive(Serialize, Deserialize)]
struct Position {
    digest: [u8; 32],
    byte: usize,
    line: usize,
}

struct Page {
    limit: usize,
    matches: Vec<Value>,
    read: usize,
    lines: usize,
    bytes: usize,
    keys: usize,
    deadline: Instant,
}

impl Page {
    fn full(&self) -> bool {
        self.line_budget_spent()
            || self.keys >= scan::PAGE_KEYS
            || self.read > MAX_READ - scan::MAX_TEXT
    }

    fn line_budget_spent(&self) -> bool {
        self.matches.len() >= self.limit || self.lines >= MAX_LINES || self.bytes >= MAX_OUTPUT
    }

    fn push(&mut self, value: Value) -> Result<bool, String> {
        let size = serde_json::to_vec_pretty(&value)
            .map_err(|e| e.to_string())?
            .len();
        if size > MAX_OUTPUT {
            return Err(CAPACITY.into());
        }
        if self.bytes + size > MAX_OUTPUT {
            return Ok(false);
        }
        self.bytes += size;
        self.matches.push(value);
        Ok(true)
    }
}

struct Lines {
    matcher: LineMatcher,
    glob: GlobFilter,
    context: usize,
    text: TextPayloadOptions,
    recovery: Option<String>,
}

enum Filter {
    Paths {
        substring: String,
        regex: Option<regex::Regex>,
    },
    Lines(Box<Lines>),
}

pub(super) async fn call(
    state: &AppState,
    name: &str,
    args: &Value,
) -> Result<ToolCallResult, String> {
    let deadline = Instant::now() + TIME;
    tokio::time::timeout(TIME, run(state, name, args, deadline))
        .await
        .map_err(|_| TIMEOUT.to_owned())?
}

async fn run(
    state: &AppState,
    name: &str,
    args: &Value,
    deadline: Instant,
) -> Result<ToolCallResult, String> {
    let is_grep = name == "grep_search";
    if is_grep && !state.rg_available {
        return Err(RIPGREP_UNAVAILABLE_MESSAGE.into());
    }
    let query = string_arg(args, "query")?;
    let glob = optional_string_arg(args, "glob");
    if query.len() > 8192 || glob.as_ref().is_some_and(|s| s.len() > 4096) {
        return Err("scan_capacity: query or glob too long".into());
    }
    let requested = usize_arg(args, "limit", if is_grep { 50 } else { 20 });
    let limit = requested.clamp(1, if is_grep { 500 } else { 200 });
    let regex = bool_arg(args, "regex", false);
    let case = bool_arg(args, "caseSensitive", false);
    let context = clamped_usize_arg(args, "contextLines", 0, 0, 20);
    let text = TextPayloadOptions::from_arguments(args, true);
    let mut result = if is_grep {
        validate_format_arg(args)?;
        json!({"query":query,"regex":regex,"caseSensitive":case,"glob":glob,"contextLines":context})
    } else {
        let mode = optional_enum_string_arg(args, "mode", &["substring", "regex"])?
            .unwrap_or_else(|| "substring".into());
        json!({"query":query,"mode":mode})
    };
    let mut filters = result.clone();
    if is_grep {
        filters["includeText"] = json!(text.include_text);
        filters["maxTextChars"] = json!(text.max_text_chars);
        filters["format"] = json!(args["format"].as_str().unwrap_or("pretty"));
    }
    let binding = Binding::new(state, name, &filters)?;
    let _permit = state.cursors.admit(&binding)?;
    let mut cursor: Frontier = match args.get("cursor") {
        Some(token) => state
            .cursors
            .open(&binding, token.as_str().ok_or("invalid_cursor")?)?,
        None => Frontier::default(),
    };

    let mut mounts = state.router.mounts();
    let mut relative = glob.clone();
    let mut scoped = false;
    let filter = if is_grep {
        if let Some((glob, prefix)) = glob
            .as_deref()
            .and_then(|g| literal_glob_prefix(g).map(|p| (g, p)))
        {
            state
                .check_path(&prefix, deep_obsidian_control::Action::Read)
                .map_err(|e| e.to_string())?;
            let (mount, translated) = state
                .router
                .grep_scope(&prefix, glob)
                .map_err(|e| e.to_string())?;
            // Stripping the mount must not turn Team/*.md into a
            // recursive basename glob. Keep the root anchor.
            relative = Some(if !mount.is_root() && !translated.contains('/') {
                format!("/{translated}")
            } else {
                translated
            });
            mounts = std::slice::from_ref(mount);
            scoped = true;
        }
        let recovery = optional_enum_string_arg(args, "onNoteChanged", &["restart", "skip"])?;
        if recovery.is_some() && cursor.inside.is_none() {
            return Err("onNoteChanged requires an intra-note cursor".into());
        }
        Filter::Lines(Box::new(Lines {
            matcher: LineMatcher::new(&query, regex, case).map_err(|e| e.to_string())?,
            glob: GlobFilter::new(relative.as_deref()).map_err(|e| e.to_string())?,
            context,
            text,
            recovery,
        }))
    } else {
        let regex = if result["mode"] == "regex" {
            Some(
                RegexBuilder::new(&query)
                    .case_insensitive(true)
                    .build()
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };
        Filter::Paths {
            substring: query.to_lowercase(),
            regex,
        }
    };
    let grep = is_grep.then_some(scan::Grep {
        query: &query,
        regex,
        glob: relative.as_deref(),
    });
    let mut page = Page {
        limit,
        matches: Vec::new(),
        keys: 0,
        read: 0,
        lines: 0,
        bytes: 0,
        deadline,
    };
    // Explicit recovery can leave a deleted, unreadable or oversized note
    // without forcing another read of the failing body.
    if matches!(&filter,Filter::Lines(lines) if lines.recovery.as_deref() == Some("skip")) {
        cursor.skipped = true;
        cursor.inside = None;
    }
    let mut last_consumed = None;
    while let Some(mount) = mounts.get(cursor.mount) {
        let range = scan::Range {
            key: &cursor.path,
            inclusive: cursor.inside.is_some(),
            grep,
            deadline,
        };
        let keys = if is_grep && !mount.backend.descriptor().supports(Capability::GrepSearch) {
            Err(deep_obsidian_backend::BackendError::Unsupported(
                RIPGREP_UNAVAILABLE_MESSAGE.into(),
            ))
        } else {
            mount.backend.seek(range).await
        };
        let keys = match keys {
            Ok(keys) => keys,
            Err(e)
                if scoped
                    || mounts.len() == 1
                    || cursor.inside.is_some()
                    || e.is_scan_capacity() =>
            {
                return Err(e.to_string())
            }
            Err(_) => {
                cursor.missing.insert(mount.id.clone());
                cursor.advance_mount();
                continue;
            }
        };
        if let Some(count) = keys.candidates {
            cursor.candidates.insert(cursor.mount, count);
        }
        if cursor.inside.is_some() && keys.paths.first() != Some(&cursor.path) {
            return Err(changed(&mount.to_logical(&cursor.path)));
        }
        let mut more = false;
        for path in keys.paths {
            if page.full() {
                more = true;
                break;
            }
            if Instant::now() >= deadline {
                return Err(TIMEOUT.into());
            }
            let logical = mount.to_logical(&path);
            // Resolve against the full routing table, including hidden mounts.
            // A physical folder shadowed by a nested mount is never a second
            // source of content for the same logical name.
            let router = state
                .access
                .as_ref()
                .map(|a| &a.original_router)
                .unwrap_or(&state.router);
            let visible = !path.ends_with('/')
                && router
                    .resolve(&logical)
                    .is_ok_and(|r| r.mount.id == mount.id);
            if visible {
                match &filter {
                    Filter::Paths { substring, regex } => {
                        let found = match regex {
                            Some(re) => re.is_match(&logical),
                            None => logical.to_lowercase().contains(substring),
                        };
                        if found
                            && !page.push(file_path_match_json(&index_search::FilePathMatch {
                                path: logical,
                                matched_on: if regex.is_some() {
                                    "regex"
                                } else {
                                    "substring"
                                }
                                .into(),
                            }))?
                        {
                            more = true;
                            break;
                        }
                    }
                    Filter::Lines(lines) if lines.glob.is_match(&path) => {
                        let body = match mount.backend.scan_text(&path).await {
                            Ok(body) => body,
                            Err(e)
                                if cursor.inside.is_some()
                                    && (e.io_kind() == Some(std::io::ErrorKind::NotFound)
                                        || (matches!(e, deep_obsidian_backend::BackendError::ScanTextTooLarge)
                                            && lines.recovery.is_none())) =>
                            {
                                return Err(changed(&logical))
                            }
                            Err(e)
                                if scoped
                                    || mounts.len() == 1
                                    || cursor.inside.is_some()
                                    || e.is_scan_capacity() =>
                            {
                                return Err(e.to_string())
                            }
                            Err(_) => {
                                // A failed read may have consumed the full allowance.
                                page.read += scan::MAX_TEXT;
                                cursor.missing.insert(mount.id.clone());
                                break;
                            }
                        };
                        if let Some(position) =
                            lines.scan(&logical, body.as_deref(), &mut page, &cursor)?
                        {
                            cursor.path = path;
                            cursor.inside = Some(position);
                            more = true;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            cursor.path = path;
            cursor.inside = None;
            page.keys += 1;
        }
        if more {
            if let Some((index, key)) = last_consumed {
                cursor.mount = index;
                cursor.path = key;
            }
            break;
        }
        // Probing later mounts proves continuation. It must not move the
        // live frontier past keys that could be inserted after this response.
        if page.full() && last_consumed.is_none() {
            last_consumed = Some((cursor.mount, cursor.path.clone()));
        }
        cursor.advance_mount();
    }
    binding.revalidate(state, name, &filters)?;
    let truncated = cursor.mount < mounts.len();
    result["truncated"] = json!(truncated);
    result["consistency"] = json!("live");
    result["limit"] = json!(limit);
    if requested != limit {
        result["limitRequested"] = json!(requested);
    }
    if truncated {
        result["nextCursor"] = json!(state.cursors.seal(&binding, &cursor)?);
    }
    let candidate_limited = is_grep && mounts.iter().any(|m| m.backend.candidate_limited_grep());
    result["exhaustive"] =
        json!(!candidate_limited && cursor.missing.is_empty() && !cursor.skipped);
    if candidate_limited {
        result["exhaustiveNote"] = json!(NON_EXHAUSTIVE_GREP_NOTE);
    }
    if !cursor.candidates.is_empty() {
        result["candidateCount"] = json!(cursor.candidates.values().sum::<usize>());
    }
    if !cursor.missing.is_empty() {
        result["degraded"] = json!(true);
        result["missingBackends"] = json!(cursor.missing);
        result["degradationReason"] = json!("One or more mounts could not be fully searched.");
    }
    if cursor.skipped {
        result["skippedChangedNote"] = json!(true);
    }
    result["count"] = json!(page.matches.len());
    result["matches"] = Value::Array(page.matches);
    Ok(json_text_result_from_arguments(args, result))
}

impl Frontier {
    fn advance_mount(&mut self) {
        self.mount += 1;
        self.path.clear();
        self.inside = None;
    }
}

fn changed(path: &str) -> String {
    format!("note_changed: {path:?}. Retry the same cursor with onNoteChanged=restart to rescan this note or skip to omit it.")
}

impl Lines {
    fn scan(
        &self,
        path: &str,
        body: Option<&str>,
        page: &mut Page,
        cursor: &Frontier,
    ) -> Result<Option<Position>, String> {
        let mut byte = 0;
        let mut line = 1;
        let Some(body) = body else {
            // A binary detection may have read the full allowance.
            page.read += scan::MAX_TEXT;
            return if cursor.inside.is_some() {
                Err(changed(path))
            } else {
                Ok(None)
            };
        };
        page.read += body.len();
        let fingerprint = std::cell::OnceCell::<[u8; 32]>::new();
        let digest = || *fingerprint.get_or_init(|| Sha256::digest(body.as_bytes()).into());
        if let Some(position) = &cursor.inside {
            if self.recovery.as_deref() != Some("restart") {
                if digest() != position.digest {
                    return Err(changed(path));
                }
                byte = position.byte;
                line = position.line;
            }
        }
        let start = byte;
        for raw in body[start..].split_inclusive('\n') {
            if page.line_budget_spent() {
                break;
            }
            if Instant::now() >= page.deadline {
                return Err(TIMEOUT.into());
            }
            let text = raw.strip_suffix('\n').unwrap_or(raw);
            if text.len() > MAX_LINE {
                return Err(CAPACITY.into());
            }
            let mut submatches = Vec::new();
            for occurrence in self.matcher.occurrences(text) {
                if submatches.len() >= 4096 {
                    return Err(CAPACITY.into());
                }
                if Instant::now() >= page.deadline {
                    return Err(TIMEOUT.into());
                }
                submatches.push(GrepSubmatch {
                    start: occurrence.start(),
                    end: occurrence.end(),
                    text: occurrence.as_str().to_owned(),
                });
            }
            if !submatches.is_empty() {
                let mut before = Vec::new();
                let mut after = Vec::new();
                let mut remaining = MAX_OUTPUT;
                let mut context = |line_number, value: &str| -> Result<GrepContextLine, String> {
                    remaining = remaining.checked_sub(value.len()).ok_or(CAPACITY)?;
                    Ok(GrepContextLine {
                        line_number,
                        line_text: value.trim_end_matches('\r').to_owned(),
                    })
                };
                if self.context != 0 {
                    for (i, s) in body[..byte]
                        .rsplit_terminator('\n')
                        .take(self.context)
                        .enumerate()
                    {
                        before.push(context(line - 1 - i, s)?);
                    }
                    before.reverse();
                    if raw.ends_with('\n') {
                        for (i, s) in body[byte + raw.len()..]
                            .split('\n')
                            .take(self.context)
                            .enumerate()
                        {
                            after.push(context(line + 1 + i, s)?);
                        }
                    }
                }
                let item = GrepMatch {
                    path: path.into(),
                    line_number: line,
                    line_text: text.into(),
                    submatches,
                    context_before: before,
                    context_after: after,
                };
                if !page.push(grep_match_json(&item, self.text))? {
                    break;
                }
            }
            page.lines += 1;
            byte += raw.len();
            line += 1;
        }
        Ok((byte < body.len()).then(|| Position {
            digest: digest(),
            byte,
            line,
        }))
    }
}
