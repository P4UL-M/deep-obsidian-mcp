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
The Rust adapter uses a separate frozen transport in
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
