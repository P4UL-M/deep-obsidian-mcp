# Hindsight 1.3.2 protocol trial

Run the protocol replay and the seven fault/acceptance tests offline with Python
3.10+ and the standard library. The replay returns every approved segment to
challenge local scoping, correction and erasure rules. Its scores cover the
harness only.

```sh
python3 -I -B scripts/memory-trial/benchmark.py
python3 -I -B scripts/memory-trial/test_benchmark.py
```

For a provider run, supply the port of a freshly provisioned, unauthenticated
1.3.2 test process with disposable storage, isolated workers, local models and
no egress. Destroy the process and storage after the run. The script connects
directly to IPv4 loopback, checks the reported version, requires a 404 on stats
for three newly generated bank IDs, then creates the banks. It deletes only
banks whose creation it verified. Inspect `error` and `cleanup_failed` even on
a partial report. A nonzero exit indicates protocol or cleanup failure. This
trial has no engine selection threshold.

```sh
python3 -I -B scripts/memory-trial/benchmark.py --disposable-port PORT
```

## Scoring

The HTTP probe exercises the candidate provider's wire contract directly.
The Rust adapter also uses an offline frozen transport in
[`tests/provider.rs`](../../rust/crates/deep-obsidian-memory/tests/provider.rs).
The experiment treats a stable vault as the only bank namespace.

- A and B have separate private tea preferences. They share three evidence
  revisions covering a confirmed Friday release, an assistant's Sunday idea and
  a correction to Monday. Every retain carries one approved sentence or segment
  with speaker context, a new document ID and an operation UUID. The trial
  verifies each async receipt and resolves the resulting units by revision.
- Each source has one narrow bilingual lexical label. A label hit requires its
  anchor without a competing anchor, explicit negative or wrong modality from
  the small fixture vocabulary. Actor coverage is recorded both in unit text
  alone and with submitted context. The harness binds a single matching raw
  unit unless its text assigns the wrong actor. Unit identity, text and type must
  still match on recall. This lexical proxy cannot establish general entailment.
- Both members ask four questions in French and English. They request a private
  preference, the original Friday answer as known before correction, the Monday
  answer after correction and the assistant's suggestion. A seventeenth query
  checks B's preference after deleting A's evidence. Each profile returns up to
  16 candidates for evaluation under a 1,024-token provider fact-text request.
  The trial records expected document presence, lexical label presence and the
  first eligible result after **local** temporal and intent filtering. Speaker,
  event order and roles come from the frozen witness. Missing candidates count
  as misses. These labels do not measure free-form answer quality or provider
  ranking across banks.
- The harness restricts dispatch locally, probes a repeated shared alias, revokes
  B's shared grant and checks three forbidden scopes before making any calls.
  It checks private markers in remote recall responses. This isolates the trial
  by bank. Real authentication, concurrent revocation and MCP remain separate
  integration gates.
- A local erasure barrier precedes remote document deletion. The test checks a
  direct unit listing and two subsequent queries. It cannot certify erasure
  of historical traces, observations, maintenance jobs or backups.
- Cost counts HTTP JSON body bytes and nearest-rank p95 per endpoint. Delivery
  timings include polling every 250 ms. Token and monetary cost stay null when
  unavailable.

## Measured chunk baseline

[Chunk-only capture](hindsight-1.3.2-chunks.json) used a disposable instance with
LLM disabled, local hash embeddings and RRF. All five stored units were verbatim.
The expected document appeared in 13 of 17 trials (76.47%). Two misses concern
the same French query for the English Friday decision, once per member. The
other two were cross-language private tea questions. The 38 recall calls
included three checks around deletion and one scoped call. Their HTTP p95 was
11.527 ms. The corpus is too small for a quality gate.

Keep chunk and extraction runs separate. Record the embedding, reranking and
LLM configuration for each run. Verify model usage out of band before treating
a verbatim response as an extracted fact.

## Live loopback comparison

[Aggregate measurements](hindsight-1.3.2-local.json) cover five approved synthetic
documents per arm, two users, private A and B plus shared S. The 17 questions
repeat translations and scenarios. Each arm ran once with new bank IDs. An
expected document hit means retrieval reached a revision. The local check also
requires the expected lexical witness, allowed audience, intent and time.
The small fixed vocabulary cannot certify entailment. **Keep the provider
decision open.** The current extractor lost a material correction. An unrelated
private preference also changed meaning under paraphrase despite matching its
anchor. The label score therefore overestimates semantic quality.

| Capture and embedding | Expected revision | First locally accepted | Actor in unit text | Median delivery ms | Recall p95 ms | Reply bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Chunks, hashed terms | 13/17 | 13/17 | 5/5 | 539.6 | 11.527 | 25,142 |
| Chunks, multilingual | 17/17 | 17/17 | 5/5 | 532.4 | 13.773 | 40,521 |
| Local extraction, multilingual | 17/17 | 13/17 | 4/5 | 8,327.6 | 15.110 | 37,312 |
| Local extraction, single-sentence correction | 17/17 | 17/17 | 4/5 | 8,846.7 | 23.659 | 38,745 |

The last three runs used the same local multilingual embedding model and RRF.
A raw document match cannot repair missing decision evidence. In the full
extraction run the model preserved the acknowledgement of a correction and
lost the Monday date. The four misses are the same corrected decision requested
in two languages by two members. There is no Friday fallback. For the last row
we deliberately selected only the second approved sentence of `d2` in a fresh
bank, retaining its separately assigned speaker. The Monday anchor returned.
This is a post-hoc diagnostic on one failure. The speaker still required
external context. No automatic split policy follows from this sample.

### Local settings and cost boundary

The disposable Hindsight 1.3.2 processes used separate embedded PostgreSQL
directories (pg0-embedded 0.18.1), IPv4 loopback, an empty process environment
apart from trial configuration, RRF and no external inference. Recreate on
an isolated machine with fresh storage for each arm. Select the embeddings
provider `openai` pointed at a local compatible endpoint. The 384-dimensional
[MiniLM snapshot](https://huggingface.co/sentence-transformers/paraphrase-multilingual-MiniLM-L12-v2/tree/e8f8c211226b894fcb81acc59f3b34ba3efd5f42)
used the ARM64 qint8 ONNX graph, tokenizer truncation at 128, masked mean
pooling and L2 normalization on CPU. For extraction use a local compatible
chat endpoint with the [Qwen2.5 1.5B Instruct 4-bit snapshot](https://huggingface.co/mlx-community/Qwen2.5-1.5B-Instruct-4bit/tree/8b403126fc14f14cfc99bb4cfa72ecbc129ea677),
MLX LM 0.32.2, chat template, greedy decoding and at most 768 generated tokens.
The endpoint uses the supplied messages for JSON-object requests. It does
not enforce grammar. Disable observations. Use `LLM_PROVIDER=none` for the
chunk control. Rerun the same CLI with `--single-sentence` only for the last row.

Across five deliveries in the full extraction arm, the local generation
endpoint counted 18,555 input and 326 output tokens in 38.44 s. The last arm
used 18,547 and 331 in 41.744 s. Both counts exclude startup probes and the
separate recovery trial. No chat generation was observed during recall.
The 38 HTTP recall calls per arm sent 7,148 body bytes. The table counts only
their reply bodies. Retain-to-list includes queueing and polling. A p95 over
these local HTTP calls excludes Rust federation, model answering, MCP and
background maintenance. No electricity, embedding token or USD estimate is
available. No quality, latency or cost threshold can be established here.

### Adapter and transfer

On a fresh **chunk-only** trial instance the opt-in test captures actual HTTP
exchanges in memory, drops its generated bank and compares those exchanges
against the Rust delivery and fact retrieval ports. A local approved witness
supplies the returned claim. There is no Rust HTTP client on the serving path.

```sh
HINDSIGHT_TRIAL_PORT=PORT cargo test --locked -p deep-obsidian-memory --test real_wire -- --ignored
```

[Restore replay](restore.py) requires its own empty disposable 1.3.2 process
and worker. The script accepts only `python3 -I scripts/memory-trial/restore.py
--synthetic` (port 38173) or `--synthetic-llm` (38175). Use these flags only
with the dedicated instances above. Discard local database files and transfer
storage afterwards. Never attach a live bank, reuse a service or upload an
external archive.

The LLM run exported two documents into 2,961 bytes in 431 ms. Restore took
654 ms. Both document IDs and witness contexts survived. Both unit IDs and
both chunk IDs changed. Local mappings must be rebuilt from immutable revision
witnesses. Deleting a document on the source took 11 ms. Its restored copy and
the earlier ZIP still held that evidence. The harness rejected a stale restore
against the surviving revision set. The fresh source archive no longer matched
the deleted markers under inspection. This leaves real backup expiry, durable
erasure fences, in-flight work, trace storage and remote copies to verify.
