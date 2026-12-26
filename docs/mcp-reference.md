# MCP reference

The tools, resources, and prompts the server exposes to MCP clients. For setup
and usage, see the top-level [USAGE.md](../USAGE.md).

## Tools

- `vault_info` — vault metadata and index status
- `load_knowledge` — load durable project/agent knowledge
- `recommend_folder` — suggest a destination folder for a note
- `list_children` — list a folder's contents (`foldersOnly:true` for subfolders only)
- `read_file` — read a whole note or a line range (`startLine`/`endLine`)
- `find_files` — find notes by substring or regex path match
- `grep_search` — search live note contents by matching line
- `build_index` — force an explicit index rebuild
- `hybrid_search` — BM25 + semantic ranking (`bm25Weight:0` = semantic-only, `semanticWeight:0` = BM25-only)
- `related_notes` — notes related by subject similarity
- `graph_traverse` — traverse wiki-link graph (`direction:"incoming"`, `depth:1` for backlinks)
- `upsert_note` — create/update a markdown note
- `edit_note` — change part of a note, addressed literally (`old`/`new`) or by heading
- `request_vault_upload` — mint an out-of-band upload URL for binary/large files

### Conditionally advertised tools

The server builds `tools/list` for the caller's current mounts.

1. **Line search** — at least one authorized mount must support `grep-search`.
   Filesystem mounts still require a resolved `rg` for this capability.
   CouchDB and Algolia supply it independently.
2. **multiple mounts** — a multi-mount vault adds a required `scope` argument to the recall
   tools that rank (`hybrid_search`, `load_knowledge`, `search_artifacts`). It adds no tool
   and removes none; a single-mount vault's list is unchanged.
3. **mount capabilities** — a mount declares what its storage can do
   (`vault_info.mounts[].capabilities`), and these five tools appear only when at least one
   mount has the capability they need:

| Tool | Needs | What it does |
|---|---|---|
| `note_history` | `version-history` | List a note's retained versions, newest first, with each version's author and timestamp. Retention keeps the most recent versions plus anything inside the mount's age window, so older versions may be absent. `limit` (default 50, max 500) bounds the answer; because the order is newest-first it keeps the most recent versions, and when it cut the list short the payload also carries `truncated: true`, `totalCount` and `truncationNote`. An untruncated answer carries none of those keys. |
| `read_version` | `version-history` | Read one specific, possibly superseded version, reassembled from the mount's history. Take the `versionId` from `note_history`. |
| `resolve_divergence` | `version-history` | Return a diverged note's current head, the version it overtook, and their common ancestor, so **you** can three-way merge them. The server never merges: a wrong automatic merge produces plausible text and is nearly undetectable. Write the result with `upsert_note` and `resolveDivergence: true` to clear the mark. |
| `delete_note` | `soft-delete` | Soft-delete a note whose removal is observable to other participants and recoverable: it leaves listings and search, and the payload's `howToRecover` says how to undo it **on that mount**. Recovery differs per backend — see the table below. |
| `rename_note` | `rename` | Move a note within one writable mount and repair its inbound wikilinks. Both paths require write permission; protected paths, cross-mount moves and basename collisions within that mount are refused. |

#### Rename recovery

`rename_note` reads current backend content to find links, including on mounts
without a local index. Paths stored inside wikilinks are mount-relative; explicit
`./` and `../` targets are resolved using the linking note's folder. Self-links,
fragments, aliases (including escaped table aliases) and embeds are repaired.
When the moved note changes folders, its outgoing relative wikilinks retain
their original targets.

The move reports `atomic`; the link repair pass is separate and changes at most
500 notes per call. `linkingTruncated` signals remaining work and
`linkRewritesFailed` names individual write failures. Inspect the destination,
resolve reported errors, then resume with the same `from`/`to` and
`expectedHash` set to the returned `newHash`. A missing source requires that hash;
an arbitrary existing destination is never accepted as proof of a prior move.
A hash-verified pair of identical copies left by a non-atomic remote move can
also finish source removal. `dryRun` reports the observed `previousHash` and
candidate linking notes without writing.

Linux and macOS use exclusive filesystem rename operations. Other platforms
use exclusive hard-link creation followed by source removal and report
`atomic:false`. Remote backends copy first, then remove the source with its
copied revision. CouchDB can enforce that revision through compare-and-swap;
Algolia has no CAS and retains its existing version-history/divergence model.
Do not treat `atomic:false` as a transactional move across paths or link repairs.

`version-history` also adds the `resolveDivergence` argument to `upsert_note`.

The two capabilities are checked **separately**, because they come apart **in both
directions**: a read-only Algolia mount has a version history and no soft delete; a writable
CouchDB mount has a soft delete and no version history.

#### What a delete leaves behind, per backend

`delete_note` means the same thing to a caller everywhere — the note leaves every listing,
every enumeration and every search, and the removal replicates to the other participants —
but what is left to recover from differs, so the payload states it per call rather than
letting a client assume.

| Mount | `recoverableFrom` | How to undo it |
|---|---|---|
| Algolia | The version the tombstone superseded | `read_version` that version, then `upsert_note` it back. The whole retained history survives the delete. |
| CouchDB (LiveSync) | **Absent** — this mount has no `version-history` capability, so there is no `versionId` any tool could read | Reading the path still returns its **last** content — `read_file` for a note, `read_artifact` for an attachment — because the tombstone keeps the stored content it was made from. `upsert_note` it back and the note is live again, on every device that syncs the vault. Nothing older than that last content survives, and `note_history` / `read_version` do not exist for such a vault. |
| Filesystem | n/a | Refused. This surface exposes no deletion of local vault files. |

An absent `recoverableFrom` therefore means "there is no version a versioned read could
serve", **not** "the content is gone". `howToRecover` is present on every successful delete
and is the field to follow.

Deleting an already-deleted note is a successful no-op with `alreadyDeleted: true`, and on a
CouchDB mount it reports the revision the tombstone already had — a repeated delete
replicates nothing.

The four history/delete tools take no `scope`; each takes a `path`, so the mount is determined by
longest-prefix match exactly as it is for `read_file` — a `scope` would be a second,
redundant way to say the same thing, and a way for the two to disagree.

An advertised tool may still refuse a particular `path`: the mount that owns it may lack the
capability. That refusal names the mount, its backend kind, and the mounts that do support
the operation.

**`delete_note` is not deletion of local vault files, and this surface must never gain it.**
It exists only for a backend whose removal is observable and recoverable. A filesystem mount
refuses it, and a single-mount filesystem vault does not advertise it at all.

A remote mount that is **read-only** refuses it too, and says so differently: the backend
can soft-delete, but the mount did not set `"writable": true`. The refusal names that setting
rather than claiming the removal would be a local unlink.

### Concurrent mutations

Within one server process, mutations to the same stored note acquire a shared
mutex before reading its authoritative content. The mutex covers the
`expectedHash` check, edit derivation and completion of the storage write. A
queued request reads the result of the preceding mutation: an old hash conflicts,
while an unguarded patch applies to the latest content. Blind upserts still
replace content intentionally.

Locks are shared across users and live mount reloads. Filesystem keys resolve
lexical path aliases, in-vault symlinks and aliases of the vault root; missing
create targets use their existing ancestor. Case-insensitive macOS volumes also
fold case and Unicode normalization. Remote paths retain their case, and remote
storage identities distinguish server/application/index coordinates.

Rename acquires both endpoint keys in a consistent order, then releases them
before repairing links one note at a time. The move and backlink batch are not a
vault-wide transaction. Upload bodies are staged without a note lock; only the
current-content check and final commit hold it. Cancelling the HTTP request
does not unlock an already running commit. Abandoned staging receipts discard
their temporary file or memory buffer, and failed/cancelled requests release
their upload claim for retry; a completed commit consumes it.

These locks coordinate this process's mutations. Reads and writers in Obsidian,
sync clients, other MCP processes or remote clients retain their existing
behavior. Keep `expectedHash` and backend revision/CAS guards. Ordinary filesystem
writes still use their existing write mechanics; this adds no cross-process
atomicity guarantee.

### Enumerating paths and matching lines

Only `find_files` and `grep_search` accept `cursor`. Use the same tool, identity,
filters and text options on each page. The caller can change `limit`.

| Tool | One result | Default limit | Maximum |
| --- | --- | ---: | ---: |
| `find_files` | One Markdown path, matched against the logical name | 20 | 200 |
| `grep_search` | One matching line with all its byte ranges and context | 50 | 500 |

For example, start with `{"query":"[[","limit":200,"contextLines":1}` on
`grep_search`. For the next page, send
`{"query":"[[","limit":100,"contextLines":1,"cursor":"<nextCursor>"}`.

- Append `matches` in order. `count` is this page's length. `limit` is the effective
  page size. `limitRequested` records a clamped request.
- Continue **while `truncated` is true**, even after zero matches. Only then is
  `nextCursor` present. It means more scope remains to scan. The next page may be empty.
- Check **`exhaustive` separately**. It describes coverage across the traversal so far.
  An exhaustive first page can be truncated. A final page can still be partial.
  `degraded`, `missingBackends` and `degradationReason` identify failed mounts.
  `candidateCount` counts candidate chunks on bounded mounts reached so far.
  `lineTextTruncated` applies only to the projected text.
- `consistency: "live"` uses configured mount order and bytewise mount-relative paths.
  Inserting or deleting earlier paths cannot shift the next page. A late insertion
  behind the frontier is missed. Renaming a seen note forward can repeat it.
  There is no global revision guarantee.
- If the server returns `note_changed`, retry the **same cursor** with
  `"onNoteChanged":"restart"` to rescan that note from line one. Discard its old
  lines first. To omit the rest of the note, use `"onNoteChanged":"skip"`.
  This sets `skippedChangedNote: true` and `exhaustive: false`. Omit the recovery
  option on subsequent pages. A removed note can be skipped.
- Each continuation expires after ten minutes. A restart, mount reload, changed
  access, tampering or different filters invalidate it. Start a new traversal after
  `expired_cursor` or `invalid_cursor`. Retry the same page after `scan_busy`.
  A timeout or capacity error never certifies completion. Narrow the scope or
  context when necessary.

See the [backend costs and budgets](behavior-contract.md#line-search-per-backend).
`list_children` still reports `foldersTruncated` and `foldersTruncatedReason`
when a provider caps folder enumeration.

#### Recall on a native-recall mount

`hybrid_search` and `load_knowledge` gain `nativeRecall`, `recallMode`, `mountId` and
`exhausted` only when the answer came from a **mount's own index** rather than from the local
one — and then omit `semanticBackend`, `degraded`, `semanticScore` and `bm25Score`, which
describe the local ranker and would be fabricated values here.

`exhaustive` and `exhausted` are different facts and are not unified:

- `exhaustive: false` (grep) — the search did not look everywhere, so an empty result is not
  proof of absence;
- `exhausted: false` (recall) — the search looked everywhere, and there are simply more
  results than `limit` asked for.

No payload advertises a continuation a caller cannot take: a tool that reports more results
must either declare the argument that fetches them or offer no cursor at all.

### Authoring tool notes

- **`upsert_note`** — generic create/update with explicit `content`, or
  `frontmatter` + `title` + `body` — mutually exclusive modes (the input
  schema encodes this as a `oneOf`). Sending both `content` and `body` is
  accepted only when their text is identical (the call succeeds with a
  `warning` in the result); diverging text is rejected. No implicit title
  injection.
- **`edit_note`** — change part of an existing note. Two ways to address the
  region, mixable in one atomic batch: `old`/`new` replaces exact text, and is
  the only form that reaches frontmatter, preamble prose, a heading line itself,
  or a span crossing section boundaries (`new:""` deletes); `heading` declares a
  section's body without having read it, and creates it with `createIfMissing`
  plus optional `after`/`before` placement. The request costs what the change
  costs rather than the size of the note, which is also the only way to edit a
  note too large to read back in one call. An ambiguous target — a repeated
  `old`, or a duplicated heading — is refused with the candidate line numbers
  rather than resolved to the first match. Nested subsections survive a section
  edit by default; `includeSubsections:true` opts into replacing the subtree.
  Does not accept `resolveDivergence`: a partial edit never saw the whole note,
  so it cannot assert that the note reconciles a divergence. An `expectedHash`
  conflict is triaged, not just reported: the server re-runs the same edits
  against the note as it now stands and answers retry-or-re-read — edits
  still apply (inspect the proposed diff before deciding whether to retry with
  the returned hash: a heading's body or an occurrence target may have changed),
  an anchor is gone (re-read and re-derive, failure reason forwarded),
  an anchor became ambiguous through duplication (do not retry), or the
  concurrent write already produced the intended result (nothing to retry).
  Preview diffs and failure diagnostics are bounded with a truncation notice.
- **Markdown write counts.** `upsert_note` and `edit_note` return `added` and `removed`
  line counts, on applied writes and not only on `dryRun` — the accident worth
  catching happens on the write that was not previewed. `previousHash` and
  `newHash` cannot serve this purpose: both are opaque and both change on any
  edit, so neither says how much moved. The counts can, because the caller
  already knows the magnitude it intended. They do not catch a volume-neutral
  mistake (five lines replaced by five wrong ones reads as `+5 -5`);
  `verbosity:"full"` adds a unified diff for that, and `verbosity` defaults to
  `"counts"` when absent or null. The binary upload commit path is excluded: it
  is a raw `PUT` with no MCP arguments, and line counts are meaningless for
  bytes.
- **`request_vault_upload`** — for binary or large non-markdown files, returns a
  fixed `PUT /upload` URL and `uploadHeaders.Authorization`, an upload-only
  bearer credential (not the original OAuth/service token). The same surface
  applies in classic and multiuser modes. The grant is bound to the issuing
  authorization, destination mount and path, and size/hash constraints.
  Current permissions are checked again when accepting and committing the
  upload. A completed write consumes the grant; a new request must claim it
  within five minutes. Treat the header and generated command as secrets.
  Use the new returned `curlExample` rather than the old token-in-URL format.
- **`list_children`** — inspect real vault structure instead of inferring it from
  search (`foldersOnly:true` lists only subfolders).
- **Session capture** uses `upsert_note` with an explicit Markdown path and full
  content for creation. Reuse that path, read the current hash and apply a
  targeted `edit_note` with `expectedHash` for subsequent updates. Verify the
  affected text with `read_file`. Full replacements have no reserved headings
  or automatic merge. Unknown replacement arguments are rejected before writing.

## Resources

- `obsidian://vault/info`
- `obsidian://note?path=...`
- `obsidian://heading?path=...&slug=...`
- `obsidian://block?path=...&id=...`

## Prompts

Read/synthesis workflows exposed as MCP prompts:

- `obsidian-load-context`
- `obsidian-project-briefing`
- `obsidian-daily-review`

## Packaged skills

Agent skill templates (installed with `setup-service --skills`) for operational
workflows:

- `obsidian-wiki-init`
- `obsidian-capture-session`
- `obsidian-knowledge-maintenance`

See also [agent-workflows.md](./agent-workflows.md).

The frozen contract these tools must not drift from is
[behavior-contract.md](./behavior-contract.md). For the experimental multi-mount surface —
`scope`, per-mount capabilities, and the storages behind them — see
[CONFIGURATION.md § Multiple vaults](../CONFIGURATION.md#multiple-vaults-mounts) and
[algolia-mounts.md](./algolia-mounts.md).
