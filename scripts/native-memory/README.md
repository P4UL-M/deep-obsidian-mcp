# Synthetic French and English memory replay

Run [replay.py](replay.py) from the repository root on macOS or Linux using
Python 3.10+ and a prebuilt `memory-trial` binary. Start a dedicated local model
first. Substitute its full chat completions URL, model name and binary path.

```sh
MEMORY_TRIAL_MODEL_URL=http://127.0.0.1:8080/v1/chat/completions \
MEMORY_TRIAL_MODEL_NAME=local-model \
python3 -I scripts/native-memory/replay.py /absolute/path/to/memory-trial
```

For an embedding run, also set `MEMORY_TRIAL_EMBEDDINGS_URL` and
`MEMORY_TRIAL_EMBEDDINGS_NAME`. Both URLs require HTTP, a loopback host and an
explicit port. Use credential-free endpoints. The script starts one
`--synthetic` process in a fresh temporary directory and passes only these
settings and a system PATH. Each JSON Lines exchange has a 120-second deadline.

The fixed corpus covers seven turns, a correction from Friday to Monday and
an explicit forget. The script drains queued work after each contribution
and checks the old date immediately after the correction receipt, before
draining its replacement. All questions and labels are fixed in the script.

## Reading the JSON report

- `hits` counts the seven labelled questions after correction. Each hit needs
  a complete response, a verbatim excerpt containing the required words,
  the expected speaker and status, and exactly the source ID and revision
  returned by the CLI. `top1` counts hits in first place. Per-probe `rank`
  uses those evidence checks. `words_at` checks only the words. Both ranks
  start at one. A partial response earns zero even if a rank is present.
- `abstained_on_unknown` requires a complete empty result for the ferry
  question. `leak_probes` records retired receipts or date words found in
  results. Check `correction_verified` and `erasure_verified` alongside it.
  The erasure check also requires the independent Orion fact to remain visible.
- `latency_ms` reports sample count, median and maximum by CLI operation.
  `elapsed_ms` includes process startup and shutdown. Byte counts cover the
  JSON Lines pipes. The CLI exposes no provider token usage or price, so both
  fields are null.

A completed run can report missed facts or failed checks. Keep the report
with the binary revision, model versions and settings for each comparison.
This small replay measures one synthetic session. It cannot establish model
quality across domains, physical erasure, or isolation between users.

## Structured generation and independent labels

Build the fixture with `cargo build --locked -p deep-obsidian-memory --bin memory-trial`.
Use a dedicated numeric loopback endpoint ending in `/chat/completions`.
For a small model consider applying the full-match [decoding grammar](claims.regex)
at the model server. It fixes field names and JSON syntax. The model still
chooses the number of memories (including zero), sentence numbers, categories,
statuses, conflict groups and entity names. The Rust validator resolves each
one-based number against the original UTF-8 bytes and rejects invalid batches.

Append `--paraphrases` after the binary path to change the seven queries while
keeping the receipts, speaker labels, expected values and statuses fixed. Run
with embeddings both disabled and enabled, always using the same extractor
settings. Correction and erasure scores also require the positive replacement
hit, so they can be false when just that paraphrase misses. Inspect the
individual probes separately. The replay uses only synthetic identities.

Under the same extraction environment, run the opt-in server adapter test
with `cargo test --locked -p deep-obsidian-server --test multiuser live_model_under_server_grants -- --ignored`.
The normal test suite uses a scripted endpoint to exercise race and error
paths reproducibly. The opt-in run uses the configured local extractor.

## Sandbox observation, 31 December 2026

A single local run used MLX Qwen2.5 1.5B Instruct 4-bit (greedy) and
ONNX paraphrase-multilingual-MiniLM-L12-v2 (ARM64 int8, masked mean pooling,
L2 normalization, 128 tokens). The local trial adapter applied the regex to
the decoded prefix at every step. It chose the highest scoring viable token
among the top 256 plus single ASCII tokens, allowed EOS at a complete match
and capped output at 550 tokens. The adapter was temporary. Configure
structured decoding separately when reproducing this test. Free decoding
on this small model often produced malformed JSON. An early run with
literal quotes scored 0/7. The engine rejected the malformed batches.

| Question set | Query encoder | Correct first result with exact receipt | Median recall, 15 calls |
| --- | --- | --- | --- |
| Direct | Off | 7/7 | 3.6 ms |
| Direct | On | 7/7 | 36.4 ms |
| Cross-language paraphrases | Off | 1/7 | 4.2 ms |
| Cross-language paraphrases | On | 3/7 | 18.3 ms |

With embeddings on the direct run, median capture took 4.3 ms for seven
turns. Processing one queued turn took 1,396 ms median across eight jobs.
Local generation logs counted 2,170 prompt tokens and 241 generated tokens.
That excludes embedding work. There was no metered API bill. Runtime and
electricity costs were not measured. The test stopped returning the old
revision before the replacement was indexed. Forgetting suppressed both
revisions, preserved an unrelated receipt and left zero unsupported sources.
The unknown question produced no hit. A separate live server-fixture test
checked two private profiles and a shared one with delegation and revocation.

The score checks words, speaker, status and provenance. It does not evaluate
every kind label, entity or returned distractor. For example, the model also
indexed an administrative sentence about correcting the date and treated
a short unqualified schedule as a proposal. These queries are now development
data. Use a fresh independent set before changing thresholds or declaring
generalization. Results from other engines are outside this run.

## Follow-up through authenticated MCP

With the same local models, replaying the seven development questions after
the ranking change yielded 7/7 direct and 6/7 paraphrased first results.
The maintenance window question returned no fact. Median paraphrase recall
was 37 ms over 15 calls. The correction, erasure, unrelated receipt and
unknown-query checks passed. These seven questions informed calibration.

Within each authorized profile the usual cosine threshold is 0.50. A complete
scan with at least three comparable vectors can admit just its best result
below that threshold if it scores at least 0.40 and beats the next by 0.12.
The thresholds depend on the embedding model.

For the independent synthetic HTTP exercise, export the four loopback
settings above and run from the repository root.

```sh
cargo test --locked -p deep-obsidian-server --test multiuser \
  native_http::held_out_bilingual_receipts -- --ignored --nocapture
```

The six questions and expected receipts were fixed before testing the rule.
Direct lookups recovered all six excerpts with their expected role, status
and receipt. Paraphrases ranked five first both before and after the change.
The French question about a proposed weekday missed the English proposal.
The later confirmed date from a second contributor was found. The two dates
are separate receipts. The test checks the user role, without resolving
personal identities. The alias appears literally in the source.

The owner retrieved a competing private date. A reader with only the shared
grant saw neither that date nor its receipt. Returned excerpts about two
successive events stayed grounded in their sources. This checks the facts
exposed by MCP and leaves internal causal reasoning unevaluated.

## Opt-in causal declarations

`OpenAiExtractor::with_causal_links()` requests an additional top-level
`causes` array. Every item has three distinct, 1-based original sentence
numbers called `cause`, `effect` and `proof`. Each must also be selected as a
confirmed user observation. Use an empty array for temporal order alone.
An unsupported edge rejects the projection. The validator never creates
an edge the extractor omitted.

A single approved revision must contain all three observations. The third
statement must repeat the effect followed by “because” or “parce que” and
the cause. Case and a final period may vary. The returned proof fact carries
`causalLink.causeId` and `causalLink.effectId` scoped to its own receipt.
These identify the selected facts even if the response budget omits a fact.
This records the speaker's attribution. Independent verification of physical
causation, links between messages and traversal beyond this edge are outside
this trial. Corrections replace the visible revision as a unit. The v4 sandbox
migration starts with an empty edge table.

To exercise the authenticated HTTP path, export the two local chat settings
above. The optional ignored test needs a loopback model supporting the extended
schema. The local adapter used the earlier constrained decoder with a required
`causes` array of zero to 16 triples of positive one- or two-digit indices.
The grammar admits reversed and unsupported references for the validator to
reject. It receives no labels for the trial inputs.

```sh
cargo test --locked -p deep-obsidian-server --test multiuser \
  native_http::live_causal_receipts_through_authenticated_mcp -- --ignored --nocapture
```

## Explicit first-person comparisons

Enable `OpenAiExtractor::with_preference_comparisons()` on the existing sandbox
extractor. The model selects a numbered confirmed preference and proposes
`comparisons` with that sentence number in `quote` and literal `context`,
`preferred` and `alternative` fields. An empty array abstains. The projection
requires a single approved user statement, two distinct options and a complete
literal match of one of these forms.

- `For CONTEXT, I prefer A over B.`
- `Pour CONTEXT, je préfère A à B.`

Each slot is a single alphanumeric token, 2–64 UTF-8 bytes. Matching preserves
spelling and case. The extractor must supply the slots, including the direction.
The guard vetoes an ungrounded comparison. An independently valid ordinary
claim can still be retrieved. No assistant turn, proposal or third-person
report qualifies as personal preference evidence.

The durable worker creates a stable observation for each contributor,
vault, project, context and unordered pair. Every accepted assertion attaches
its own choice and receipt in the same commit. The profile belongs to the
vault. `contributorRef` is an opaque, vault-local author handle. Readers of
shared facts can correlate contributions inside that vault. The role and
vault on a fact apply to every supporting receipt in its observation.

The optional `preference` object includes an ID, context, state and evidence.
Each item in `evidence` carries the exact selected sentence, both alternatives,
its own source revision and its own timeline. The outer fact keeps the quote
and status of the matching contribution. Inspect the state before interpreting
an individual choice.

- `reported` has support from a single contribution.
- `repeated` needs at least two distinct message sources in agreement.
- `conflicting` exposes simultaneous opposing selections without choosing a winner.

The worker groups evidence durably. Recall uses visible receipts in the same
snapshot before ranking, with no background model call for consolidation.
A truncated candidate scan withholds the observation. The byte budget applies
to the whole observation. Oversized evidence can therefore yield an
`insufficientBudget` response. Existing facts require a fresh authorized
projection to participate in v5 comparisons. No implicit reprojection occurs.

In the authenticated sandbox, capture accepts explicit `validFrom` and
`validUntil` bounds in UTC Unix seconds. Recall accepts `validAt` and
`knownAt`. Intervals include their start and exclude their end. With no
cutoffs the server uses now. Server acquisition timestamps stay separate.
Use a new message for a new declaration. Reuse its original message ID with
the current receipt as `parent` to correct a revision. The current author
can use `forget_contribution` with `destination` and the current `source`
to remove the contribution and all its revisions. This also removes it from
historical queries. A replay fence survives. Backups and physical journal
reclamation have their own lifecycle.

### Targeted trials

Use the chat settings above and an isolated local endpoint supporting both
`claims` and `comparisons`. For constrained decoders the
[trial regex](comparisons.regex) supplies the JSON shape, including
the empty-array option. The model selects every comparison and
all of its values. Compare returned claims with structured evidence, since
a valid object can still contain an ungrounded selection.

The held-out probe prints the two exact-query ranks and the French question
ranks. Missing verified matches print as
`None`. Record them even when the test process exits successfully. The tests
use the authenticated HTTP sandbox with the encoder disabled.

```sh
cargo test --locked -p deep-obsidian-server --test multiuser \
  native_http::preferences::live_consolidation_on_two_contributors -- --ignored --nocapture
cargo test --locked -p deep-obsidian-server --test multiuser \
  native_http::native_proposal_probe::held_out_proposal_before_another_contributors_confirmation -- --ignored --nocapture
```

In a synthetic local run, Qwen2.5 1.5B Instruct 4-bit (MLX, greedy constrained
decoding) processed six fresh delta projections across the two accounts and
two vaults. The authenticated scenario took 14.06 seconds including retries
of the capture receipts, polling, ACL changes, server restart and erasure.
The six chat calls took 1.98–2.05 seconds each. No embedding service was used.
This is a contract example with exact supported phrasing.

In the separate proposal probe the direct weekday queries each verified the
matching contribution at rank 1. The French question about the original
proposal returned the later confirmed date first and the proposal second.
Speaker handles, roles, status and source receipts were distinct and correct.
Treat this as a ranking miss at top 1 with evidence present at rank 2. This
one lexical trial is independent of the earlier six-question run.

## Explicit cross-contribution citations

Use a fresh disposable sandbox with `OpenAiExtractor::with_cited_relations()`.
The authenticated `capture` schema then accepts an optional `reference` equal to
the earlier capture's `source` (sourceId and revision). Wait for indexing first.
The target must be a current, single-assertion user receipt in the same project
and vault. `parent` corrects the writer's own earlier contribution. `reference`
cites another contribution and can cross authors. Approve both the reference
and the exact text. Never append an invented witness to an ordinary user turn.

For example, after indexing “The turbine stalled.”, a second contributor
can cite its receipt with “Le voyant clignote. Cela se produit après [ref].”
Only that new delta reaches extraction. Alongside `claims`, the extended model
returns `"links":[{"kind":"after","fact":1,"proof":2}]` or an empty array.
The worker checks the full second sentence against the selected direction.
Observation pairs accept explicit `before`, `after` or `caused_by`. A confirmed
decision can explicitly cite a proposed or confirmed one via `refers_to`.
The bilingual sentence forms are listed in
[the validator](../../rust/crates/deep-obsidian-memory/src/extract/validate.rs).
A user's causal assertion records attribution, not an independent experiment.

Search by the cited fact's terms to find its dependents. Inspect `citation.kind`,
`proof` and `target` in the matching fact. The two authors, statuses, timelines
and receipts remain separate. Only a single hop within the complete authorized
candidate window is supported. A correction never retargets a citation.
Erasure removes the edge even from historical recall. Older sandbox databases
remain readable with the feature disabled. There is no backfill.

With the loopback variables above and a model that supports the links schema:

```sh
cargo test --locked -p deep-obsidian-server --test multiuser \
  native_http::citations::live_receipts_with_a_configurable_local_model -- --ignored --nocapture
```

The separate historical probes accept the comparison schema. Run each ignored
case in `native_http::native_proposal_probe::` individually. Record rejected
extractions separately from the reported ranks. A successful process can still
show a top-1 ranking miss.
